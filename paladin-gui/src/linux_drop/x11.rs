//! X11 file drags can suppress ordinary cursor motion until the drop.

use std::cell::OnceCell;
use std::time::Duration;

use eframe::egui::{self, Event};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::protocol::xproto::{ConnectionExt, QueryPointerReply};
use x11rb::rust_connection::RustConnection;

pub(super) struct X11 {
    window: u32,
    connection: OnceCell<Option<Box<RustConnection>>>,
}

impl X11 {
    pub(super) fn new(window: &winit::window::Window) -> Option<Self> {
        let window = match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok()?,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        Some(Self {
            window,
            connection: OnceCell::new(),
        })
    }

    pub(super) fn update(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if !input.hovered_files.is_empty() {
            // winit reports the first XdndPosition only, without coordinates.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if input.dropped_files.is_empty() {
            return;
        }

        // Prefer a native position delivered with the drop. Querying later
        // could sample a pointer that has already moved to another folder.
        let latest = input
            .events
            .iter()
            .rev()
            .find(|event| matches!(event, Event::PointerMoved(_) | Event::PointerGone));
        if matches!(latest, Some(Event::PointerMoved(_))) {
            return;
        }

        let scale = input.viewport().native_pixels_per_point.map_or_else(
            || ctx.pixels_per_point(),
            |native| native * ctx.zoom_factor(),
        );
        input.events.push(pointer_event(self.query(), scale));
    }

    fn query(&self) -> Option<QueryPointerReply> {
        // Open a separate connection on the first file drag. Never consume
        // events or responses from winit's connection.
        let connection = self
            .connection
            .get_or_init(|| x11rb::connect(None).ok().map(|(conn, _)| Box::new(conn)))
            .as_ref()?;
        connection.query_pointer(self.window).ok()?.reply().ok()
    }
}

fn pointer_event(reply: Option<QueryPointerReply>, pixels_per_point: f32) -> Event {
    let Some(reply) = reply.filter(|r| r.same_screen) else {
        // Discard the previous hover target when the current one is unknown.
        return Event::PointerGone;
    };
    Event::PointerMoved(egui::pos2(
        f32::from(reply.win_x) / pixels_per_point,
        f32::from(reply.win_y) / pixels_per_point,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_drag_uses_scaled_window_coordinates_and_clears_an_unknown_target() {
        let mut reply = QueryPointerReply {
            same_screen: true,
            root_x: 900,
            root_y: 600,
            win_x: 330,
            win_y: 75,
            ..Default::default()
        };
        assert_eq!(
            pointer_event(Some(reply), 1.5),
            Event::PointerMoved(egui::pos2(220.0, 50.0))
        );
        reply.same_screen = false;
        assert_eq!(pointer_event(Some(reply), 1.5), Event::PointerGone);
        assert_eq!(pointer_event(None, 1.5), Event::PointerGone);
    }
}
