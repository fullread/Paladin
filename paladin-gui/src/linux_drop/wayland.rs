//! Receive native file drops on winit's Wayland surface. winit owns the
//! display socket. Our private queue only dispatches events it already read.

use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use wayland_client::protocol::{
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::{self, WlDataOffer},
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, backend::Backend, delegate_noop,
    event_created_child,
};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

const URI_LIST: &str = "text/uri-list";

pub(super) struct Wayland {
    stop: mpsc::Sender<()>,
    watcher: Option<thread::JoinHandle<()>>,
    state: State,
    queue: EventQueue<State>,
    // Dropped last, after the guest queue and its backend.
    _window: Arc<Window>,
}

impl Wayland {
    pub(super) fn new(window: &Arc<Window>, ctx: &egui::Context) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: this is the live wl_display of the root winit window.
        // Its Arc outlives the queue and we join the only backend clone in Drop.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend.clone());
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        conn.flush().ok()?;

        // No regular pointer events arrive during a drag. Wake the UI only
        // when there is work, without repainting/re-reading directories at idle.
        let (stop, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let watcher = thread::Builder::new()
            .name("wayland-drops".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(30))
                {
                    match backend.dispatch_inner_queue() {
                        Ok(0) => {}
                        Ok(_) => ctx.request_repaint(),
                        Err(_) => break,
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop,
            watcher: Some(watcher),
            state: State {
                surface: handle.surface.as_ptr() as usize,
                ..Default::default()
            },
            queue,
            _window: window.clone(),
        })
    }

    pub(super) fn update(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        target: Option<egui::Id>,
    ) {
        let state = &mut self.state;
        if target != state.target {
            // Never let a slow source deliver into a different folder or mount.
            state.drag = None;
            state.pending = None;
            state.target = target;
        }
        if let Err(error) = self.queue.dispatch_pending(state) {
            state.drag = None;
            state.pending = Some(Err(io::Error::other(error)));
        }
        // A previous target's rejection can reach Dolphin after our initial
        // accept. Reconfirm once per batch, only if the drag is still live.
        // Leave, Drop and a change of folder all remove it before this point.
        if let Some(drag) = &state.drag
            && let Some(data) = drag.offer.data::<Offered>()
            && data.take_confirmation()
        {
            drag.offer.accept(drag.serial, Some(URI_LIST.into()));
        }
        let _ = self.queue.flush();
        // On the release frame, have the panels hit-test the drop position
        // even if the source has not yet written its URI list.
        let released = state
            .pending
            .as_ref()
            .and_then(|t| t.as_ref().ok())
            .filter(|t| t.list.destination.is_none())
            .map(|t| &t.drag);
        if let Some(drag) = state.drag.as_ref().or(released) {
            drag.point(ctx, input);
            input.hovered_files.push(egui::HoveredFile {
                path: None,
                mime: URI_LIST.into(),
            });
        }
    }

    pub(super) fn complete_drop(
        &mut self,
        ctx: &egui::Context,
        mv: &mut crate::state::MountedVolume,
    ) -> io::Result<()> {
        let Some(transfer) = self.state.pending.take() else {
            return Ok(());
        };
        if self.state.target != Some(super::target_key(mv)) {
            return Ok(());
        }
        let mut transfer = transfer?;
        // Freeze the destination on release. Scrolling or resizing the
        // listing during a slow transfer must not redirect the import.
        let hovered =
            crate::app::transfer::hovered_target(ctx).map_or(mv.current_dir_clus, |t| t.0);
        if let Some(destination) = transfer.list.poll(hovered)? {
            let paths = super::uri::paths(&transfer.list.bytes)?;
            crate::app::import_host_paths(mv, destination, paths);
            transfer.drag.offer.finish();
            ctx.request_repaint();
        } else {
            self.state.pending = Some(Ok(transfer));
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        Ok(())
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.watcher.take() {
            let _ = thread.join();
        }
    }
}

struct Drag {
    device: WlDataDevice,
    offer: WlDataOffer,
    serial: u32,
    pos: egui::Pos2,
}

impl Drag {
    fn point(&self, ctx: &egui::Context, input: &mut egui::RawInput) {
        // wl_surface coordinates already account for monitor scaling.
        input
            .events
            .push(egui::Event::PointerMoved(self.pos / ctx.zoom_factor()));
    }
}

impl Drop for Drag {
    fn drop(&mut self) {
        self.offer.destroy();
    }
}

struct Transfer {
    drag: Drag,
    list: FileList,
}

impl Transfer {
    fn start(drag: Drag) -> io::Result<Self> {
        let (list, sender) = FileList::new()?;
        drag.offer.receive(URI_LIST.into(), sender.as_fd());
        Ok(Self { drag, list })
    }
}

struct FileList {
    destination: Option<i64>,
    stream: UnixStream,
    bytes: Vec<u8>,
    started: Instant,
}

impl FileList {
    fn new() -> io::Result<(Self, UnixStream)> {
        let (stream, sender) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        Ok((
            Self {
                destination: None,
                stream,
                bytes: vec![],
                started: Instant::now(),
            },
            sender,
        ))
    }

    // Bound just the list of host paths. File contents still stream from disk.
    fn poll(&mut self, hovered: i64) -> io::Result<Option<i64>> {
        const LIMIT: usize = 1024 * 1024;
        let destination = *self.destination.get_or_insert(hovered);
        let result = (&self.stream)
            .take((LIMIT + 1 - self.bytes.len()) as u64)
            .read_to_end(&mut self.bytes);
        if self.bytes.len() > LIMIT {
            return Err(io::Error::other("Dropped file list exceeds 1 MiB."));
        }
        match result {
            Ok(_) => Ok(Some(destination)),
            Err(e) if e.kind() != io::ErrorKind::WouldBlock => Err(e),
            Err(_) if self.started.elapsed() >= Duration::from_secs(5) => Err(io::Error::other(
                "Timed out waiting for the dropped file list.",
            )),
            Err(_) => Ok(None),
        }
    }
}

#[derive(Default)]
struct State {
    surface: usize,
    manager: Option<WlDataDeviceManager>,
    seats: HashMap<u32, (WlSeat, Option<WlDataDevice>)>,
    target: Option<egui::Id>,
    drag: Option<Drag>,
    pending: Option<io::Result<Transfer>>,
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                // Version 3 lets us negotiate copy only. Never tell a file
                // manager that Paladin moved or deleted the original files.
                "wl_data_device_manager" if version >= 3 => {
                    state.manager = Some(registry.bind(name, 3, qh, ()));
                }
                "wl_seat" => {
                    state
                        .seats
                        .insert(name, (registry.bind(name, version.min(5), qh, ()), None));
                }
                _ => return,
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some((seat, device)) = state.seats.remove(&name) {
                    if let Some(device) = device {
                        if state.drag.as_ref().is_some_and(|d| d.device == device) {
                            state.drag = None;
                        }
                        device.release();
                    }
                    if seat.version() >= 5 {
                        seat.release();
                    }
                }
                return;
            }
            _ => return,
        }
        if let Some(manager) = &state.manager {
            for (seat, device) in state.seats.values_mut() {
                device.get_or_insert_with(|| manager.get_data_device(seat, qh, ()));
            }
        }
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlDataDeviceManager);

#[derive(Default)]
struct Offered {
    files: AtomicBool,
    copy: AtomicBool,
    confirm: AtomicBool,
}

impl Offered {
    fn action(&self, action: WEnum<DndAction>) {
        let copy = action == WEnum::Value(DndAction::Copy);
        // Repeated notifications of the same action must not cause an
        // accept/action loop. A modifier change can also revoke Copy.
        if self.copy.swap(copy, Relaxed) != copy {
            self.confirm.store(copy, Relaxed);
        }
    }

    fn motion(&self) {
        // A late rejection can also follow negotiation. Motion lets us
        // restore the target without polling while the pointer is still.
        self.confirm.store(self.copy.load(Relaxed), Relaxed);
    }

    fn take_confirmation(&self) -> bool {
        self.confirm.swap(false, Relaxed)
    }
}

impl Dispatch<WlDataOffer, Offered> for State {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        data: &Offered,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } if mime_type == URI_LIST => {
                data.files.store(true, Relaxed);
            }
            wl_data_offer::Event::Action { dnd_action } => data.action(dnd_action),
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Offered::default())
    ]);

    fn event(
        state: &mut Self,
        device: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_data_device::Event;
        match event {
            // Clipboard selection is independent of file drops. Never request its data.
            Event::Selection { id: Some(offer) } => offer.destroy(),
            Event::Enter {
                surface,
                serial,
                x,
                y,
                id: Some(offer),
            } => {
                if state.target.is_none()
                    || state.pending.is_some()
                    || state.drag.is_some()
                    || surface.id().as_ptr() as usize != state.surface
                    || !offer
                        .data::<Offered>()
                        .is_some_and(|o| o.files.load(Relaxed))
                {
                    offer.accept(serial, None);
                    offer.destroy();
                    return;
                }
                offer.set_actions(DndAction::Copy, DndAction::Copy);
                offer.accept(serial, Some(URI_LIST.into()));
                state.drag = Some(Drag {
                    device: device.clone(),
                    offer,
                    serial,
                    pos: egui::pos2(x as f32, y as f32),
                });
            }
            _ if !state.drag.as_ref().is_some_and(|d| &d.device == device) => {}
            Event::Motion { x, y, .. } => {
                if let Some(drag) = &mut state.drag {
                    drag.pos = egui::pos2(x as f32, y as f32);
                    if let Some(data) = drag.offer.data::<Offered>() {
                        data.motion();
                    }
                }
            }
            Event::Leave => state.drag = None,
            Event::Drop => {
                if let Some(drag) = state.drag.take()
                    && drag
                        .offer
                        .data::<Offered>()
                        .is_some_and(|data| data.copy.load(Relaxed))
                {
                    state.pending = Some(Transfer::start(drag));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn copy_negotiation_and_later_motion_reconfirm_the_uri_target() {
        let offer = Offered::default();
        offer.action(WEnum::Value(DndAction::empty()));
        offer.motion();
        assert!(!offer.take_confirmation());

        // Dolphin can lose the initial URI target as it leaves its own
        // window. Confirm Copy even when the pointer has already stopped.
        offer.action(WEnum::Value(DndAction::Copy));
        assert!(offer.take_confirmation());
        offer.action(WEnum::Value(DndAction::Copy));
        assert!(!offer.take_confirmation());

        // The target can clear *after* Copy, too. Only one new accept is
        // needed for all motion events dispatched in the next frame.
        offer.motion();
        offer.motion();
        assert!(offer.take_confirmation());
        assert!(!offer.take_confirmation());
        offer.motion();
        assert!(offer.take_confirmation());
    }

    #[test]
    fn revoking_copy_cancels_confirmation_and_blocks_transfer() {
        for other in [
            WEnum::Value(DndAction::empty()),
            WEnum::Value(DndAction::Move),
            WEnum::Value(DndAction::Ask),
            WEnum::Unknown(8),
        ] {
            let offer = Offered::default();
            offer.action(WEnum::Value(DndAction::Copy));
            offer.motion();
            offer.action(other);
            assert!(!offer.take_confirmation());
            offer.motion();
            assert!(!offer.take_confirmation());
            assert!(!offer.copy.load(Relaxed));

            offer.action(WEnum::Value(DndAction::Copy));
            assert!(offer.take_confirmation());
            assert!(offer.copy.load(Relaxed));
        }
    }

    #[test]
    fn delayed_file_list_keeps_the_folder_under_the_pointer_at_release() {
        let (mut list, mut sender) = FileList::new().unwrap();
        sender.write_all(b"file:///tmp/name%").unwrap();
        assert_eq!(list.poll(12).unwrap(), None);
        sender.write_all(b"FE\r\n").unwrap();
        drop(sender);
        // A later frame has a different row under the same coordinates.
        assert_eq!(list.poll(99).unwrap(), Some(12));
        assert_eq!(list.bytes, b"file:///tmp/name%FE\r\n");
    }

    #[test]
    fn stalled_or_oversized_file_lists_fail_before_import() {
        let (mut list, sender) = FileList::new().unwrap();
        list.started -= Duration::from_secs(6);
        assert!(list.poll(12).is_err());
        let (mut large, mut other) = FileList::new().unwrap();
        large.bytes.resize(1024 * 1024, b'a');
        other.write_all(b"x").unwrap();
        assert!(large.poll(12).is_err());
        drop(sender);
    }
}
