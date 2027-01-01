//! Background read-only inspections of the mounted file.

use std::fs::File;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;
use paladin_core::RedSeaImage;
use paladin_core::verify::{
    BootStatus, SpaceUsage, VerifyReport, boot_status, space_usage, verify_volume,
};

use crate::state::{MountedVolume, PendingAction};

pub(crate) enum Inspection<T> {
    Running(Receiver<Result<T, String>>),
    Done(Result<T, String>),
}

impl<T: Send + 'static> Inspection<T> {
    pub(super) fn start(
        mv: &MountedVolume,
        ctx: &egui::Context,
        inspect: impl FnOnce(&mut RedSeaImage<File>) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let mut reader = match mv.inspection_reader() {
            Ok(image) => image,
            Err(err) => return Self::Done(Err(err.to_string())),
        };
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        match std::thread::Builder::new()
            .name("volume-inspection".into())
            .spawn(move || {
                let result = inspect(&mut reader);
                drop(reader);
                let _ = sender.send(result);
                ctx.request_repaint();
            }) {
            Ok(_) => Self::Running(receiver),
            Err(err) => Self::Done(Err(err.to_string())),
        }
    }

    pub(super) fn poll(&mut self) {
        if let Self::Running(receiver) = self {
            match receiver.try_recv() {
                Ok(result) => *self = Self::Done(result),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    *self = Self::Done(Err("Scan interrupted".into()))
                }
            }
        }
    }
}

pub(super) fn size(bytes: u64) -> String {
    for (divisor, units) in [(1 << 30, "GiB"), (1 << 20, "MiB"), (1024, "KiB")] {
        if bytes >= divisor {
            return format!(
                "{}.{:02} {units}",
                bytes / divisor,
                (bytes % divisor) * 100 / divisor
            );
        }
    }
    format!("{bytes} B")
}

pub(crate) struct VolumeStatus {
    pub(super) space: Result<SpaceUsage, String>,
    pub(super) boot: Result<BootStatus, String>,
}

impl VolumeStatus {
    pub(super) fn read(img: &mut RedSeaImage<File>) -> Self {
        Self {
            space: space_usage(img).map_err(|e| e.to_string()),
            boot: boot_status(img).map_err(|e| e.to_string()),
        }
    }
}

pub(super) fn update_status(ctx: &egui::Context, mv: &mut MountedVolume) {
    let revision = mv.img.revision();
    if let Some((_, existing)) = &mut mv.status {
        existing.poll();
    }
    // Finish the prior read before starting another. Its result is never
    // displayed after a mutation, including a partially failed write.
    if mv
        .status
        .as_ref()
        .is_none_or(|(old, work)| *old != revision && matches!(work, Inspection::Done(_)))
    {
        mv.status = Some((
            revision,
            Inspection::start(mv, ctx, |img| Ok(VolumeStatus::read(img))),
        ));
    }
}

pub(super) fn current_status(mv: &MountedVolume) -> Option<Result<&VolumeStatus, &String>> {
    match &mv.status {
        Some((revision, Inspection::Done(result))) if *revision == mv.img.revision() => {
            Some(result.as_ref())
        }
        _ => None,
    }
}

pub(super) fn space_label(ui: &mut egui::Ui, mv: &mut MountedVolume) {
    match current_status(mv).map(|result| result.and_then(|s| s.space.as_ref())) {
        Some(Ok(s)) => {
            ui.label(format!("Free {}  ·  Largest run {}", size(s.free_bytes), size(s.largest_free_extent_bytes)))
                .on_hover_text(format!("{} free bytes. Largest contiguous allocation: {} bytes. Volume capacity: {} bytes.",
                                       s.free_bytes, s.largest_free_extent_bytes, s.capacity_bytes));
        }
        Some(Err(err)) => {
            ui.label("Space unavailable").on_hover_text(err);
        }
        _ => {
            ui.label("Reading free space…");
        }
    }
    if mv.read_only
        && current_status(mv).is_some()
        && ui
            .small_button("Refresh space")
            .on_hover_text("Recheck free space and boot status after external edits.")
            .clicked()
    {
        mv.status = None;
        ui.ctx().request_repaint();
    }
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    if matches!(mv.pending, Some(PendingAction::Verify(None))) {
        let job = Inspection::start(mv, ctx, |img| Ok(verify_volume(img)));
        mv.pending = Some(PendingAction::Verify(Some(job)));
    }
    let Some(PendingAction::Verify(Some(work))) = &mut mv.pending else {
        return;
    };
    work.poll();
    let mut close = false;
    egui::Modal::new(egui::Id::unique("verify_volume")).show(ctx, |ui| {
        ui.set_max_width(600.0);
        ui.heading("Verify volume");
        match work {
            Inspection::Running(_) => {
                ui.spinner();
                ui.label("Checking directories and allocations…");
            }
            Inspection::Done(Err(err)) => {
                ui.label(err.as_str());
            }
            Inspection::Done(Ok(report)) => {
                ui.label(report.summary());
                if report.boot_checked {
                    ui.label("Checked native TempleOS boot records.");
                }
                if let Some(bytes) = report.unreferenced_allocated_bytes && bytes > 0 {
                    ui.label(format!("{bytes} allocated bytes have no live reference. This includes space retained after soft deletion."));
                }
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for issue in &report.issues {
                            if let Some(path) = &issue.path {
                                ui.strong(path);
                            }
                            ui.label(&issue.message);
                        }
                    });
                if report.issue_count > report.issues.len() as u64 {
                    ui.label("Showing the first 256 issues.");
                }
            }
        }
        if !matches!(work, Inspection::Running(_)) {
            close = ui.button("Close").clicked();
        }
    });
    if close {
        mv.pending = None;
    }
}

pub(crate) type StatusInspection = (u64, Inspection<VolumeStatus>);
pub(crate) type VerifyInspection = Inspection<VerifyReport>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        PaladinApp,
        clipboard_tests::frame,
        dialog_tests::click_control,
        drag_tests::{with_mounted_volume, with_test_image},
        mount_image, mount_image_with_mode,
    };
    use crate::state::AppState;
    use std::time::{Duration, Instant};

    fn ready_space(ctx: &egui::Context, volume: &mut MountedVolume) -> SpaceUsage {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            update_status(ctx, volume);
            if let Some(status) = current_status(volume) {
                return *status.unwrap().space.as_ref().unwrap();
            }
            assert!(Instant::now() < deadline, "space scan did not complete");
            std::thread::yield_now();
        }
    }

    fn run_verify(ctx: &egui::Context, volume: &mut MountedVolume) -> Result<VerifyReport, String> {
        volume.pending = Some(PendingAction::Verify(None));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ =
                crate::app::test_frame(ctx, egui::RawInput::default(), |ui| show(ui.ctx(), volume));
            match volume.pending.take() {
                Some(PendingAction::Verify(Some(Inspection::Done(result)))) => return result,
                running => volume.pending = running,
            }
            assert!(Instant::now() < deadline, "verification did not complete");
            std::thread::yield_now();
        }
    }

    #[test]
    fn boot_indicator_follows_the_live_kernel_across_an_edit() {
        let Some(stock) = crate::stock_iso() else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let copy = tmp.path().join("copy.img");
        // Copy only the bytes so a read-only distribution yields a writable fixture.
        std::io::copy(
            &mut File::open(stock).unwrap(),
            &mut File::create(&copy).unwrap(),
        )
        .unwrap();
        let ctx = egui::Context::default();
        let offset = paladin_core::iso::VOLUME_BYTE_OFFSET;
        let check = |mv: &mut MountedVolume, expected| {
            ready_space(&ctx, mv);
            let output = crate::app::test_frame(&ctx, egui::RawInput::default(), |ui| {
                crate::app::status::boot(ui, mv, None);
            });
            assert!(
                output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == expected)
                }),
                "expected {expected}"
            );
        };
        let mut read_only = mount_image_with_mode(copy.clone(), offset, true).unwrap();
        check(&mut read_only, "Bootable");
        let mut editor = mount_image(copy, offset).unwrap();
        check(&mut editor, "Bootable");
        let dir = editor.img.stat("/0000Boot").unwrap().clus;
        editor.img.delete_in(dir, b"0000Kernel.BIN.C").unwrap();
        assert!(current_status(&editor).is_none());
        check(&mut editor, "Not bootable");
        drop(editor);
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(read_only)),
        };
        click_control(&mut app, &ctx, "Refresh space");
        let AppState::Mounted(mv) = &mut app.state else {
            panic!("expected a mounted image")
        };
        check(mv, "Not bootable");
    }

    #[test]
    fn status_refreshes_after_staged_edits_and_verify_checks_the_locked_image() {
        with_mounted_volume(|mut volume| {
            let ctx = egui::Context::default();
            let before = ready_space(&ctx, &mut volume);
            volume.img.add_file(b"demo", &[42; 1024]).unwrap();
            let after = ready_space(&ctx, &mut volume);
            assert_eq!(after.free_bytes, before.free_bytes - 1024);
            let report = run_verify(&ctx, &mut volume).unwrap();
            assert!(report.ok);
            assert_eq!(report.files_checked, 1);
            assert_eq!(report.directories_checked, 1);
        });
    }

    #[test]
    fn read_only_verify_reports_the_competing_editor_then_succeeds_after_it_closes() {
        with_test_image(|path| {
            let ctx = egui::Context::default();
            let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            let mut writer = mount_image(path.to_owned(), 0).unwrap();
            writer.img.add_file(b"note", b"content").unwrap();
            let error = run_verify(&ctx, &mut mv).unwrap_err();
            assert!(error.contains("open for editing"), "{error}");
            drop(writer);
            let report = run_verify(&ctx, &mut mv).unwrap();
            assert!(report.ok);
            assert_eq!(report.files_checked, 1);
        });
    }

    #[test]
    fn refresh_space_on_a_read_only_mount_shows_an_external_edit() {
        with_test_image(|path| {
            let ctx = egui::Context::default();
            let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            let before = ready_space(&ctx, &mut mv);
            let mut writer = mount_image(path.to_owned(), 0).unwrap();
            writer.img.add_file(b"note", b"content").unwrap();
            let expected = space_usage(&mut writer.img).unwrap();
            assert!(expected.free_bytes < before.free_bytes);
            assert!(expected.largest_free_extent_bytes < before.largest_free_extent_bytes);

            let mut app = PaladinApp {
                state: AppState::Mounted(Box::new(mv)),
            };
            click_control(&mut app, &ctx, "Refresh space");
            let screen = frame(&mut app, &ctx, vec![]);
            assert!(screen.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Space unavailable")));
            assert!(screen.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Boot status unknown")));
            drop(writer);
            click_control(&mut app, &ctx, "Refresh space");
            let AppState::Mounted(mv) = &mut app.state else {
                panic!("expected mounted volume")
            };
            assert_eq!(ready_space(&ctx, mv), expected);
            let display = format!(
                "Free {}  ·  Largest run {}",
                size(expected.free_bytes),
                size(expected.largest_free_extent_bytes)
            );
            let screen = frame(&mut app, &ctx, vec![]);
            assert!(
                screen.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == display)
                )
            );
        });
    }
}
