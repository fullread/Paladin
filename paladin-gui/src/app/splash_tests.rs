use eframe::{App, egui};

use super::{
    PaladinApp, clipboard_tests::click, deleted_tests::press_key, dialog_tests::click_control,
};
use crate::state::AppState;

fn startup(ctx: &egui::Context) -> PaladinApp {
    PaladinApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()))
}

fn frame_at(app: &mut PaladinApp, ctx: &egui::Context, time: f64) -> egui::FullOutput {
    super::test_frame(
        ctx,
        egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 400.0),
            )),
            ..Default::default()
        },
        |ui| app.ui(ui, &mut eframe::Frame::_new_kittest()),
    )
}

#[test]
fn startup_art_waits_for_input_and_mount_cancel_returns_to_welcome() {
    let ctx = egui::Context::default();
    let mut app = startup(&ctx);
    let first = frame_at(&mut app, &ctx, 0.0);
    assert!(
        first
            .shapes
            .iter()
            .any(|s| matches!(s.shape, egui::Shape::Mesh(_)))
    );
    assert!(first.shapes.iter().any(|s| {
        matches!(&s.shape, egui::Shape::Text(text) if text.galley.text() == super::version_label())
    }));
    for time in [5.0, 3600.0] {
        frame_at(&mut app, &ctx, time);
        assert!(matches!(app.state, AppState::Splash(_)));
    }
    press_key(&mut app, &ctx, egui::Key::Enter);
    assert!(matches!(app.state, AppState::NoVolume));

    click_control(&mut app, &ctx, "File");
    click_control(&mut app, &ctx, "Open ISO...");
    assert!(matches!(app.state, AppState::MountDialog(_)));
    click_control(&mut app, &ctx, "Cancel");
    assert!(matches!(app.state, AppState::NoVolume));
}

#[test]
fn a_primary_click_dismisses_the_splash() {
    let ctx = egui::Context::default();
    let mut app = startup(&ctx);
    frame_at(&mut app, &ctx, 0.0);
    click(
        &mut app,
        &ctx,
        egui::pos2(300.0, 200.0),
        egui::PointerButton::Primary,
    );
    assert!(matches!(app.state, AppState::NoVolume));
}

#[test]
fn startup_fits_the_monitor_and_leaves_manual_resizing_alone() {
    for (monitor, expected) in [
        (egui::vec2(1920.0, 1080.0), egui::vec2(1280.0, 800.0)),
        (egui::vec2(1024.0, 768.0), egui::vec2(976.0, 656.0)),
    ] {
        let ctx = egui::Context::default();
        let mut app = startup(&ctx);
        let mut frame = |size| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .monitor_size = Some(monitor);
            let output = super::test_frame(&ctx, input, |ui| {
                app.ui(ui, &mut eframe::Frame::_new_kittest())
            });
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .find_map(|cmd| match cmd {
                    egui::ViewportCommand::InnerSize(size) => Some(*size),
                    _ => None,
                })
        };
        assert_eq!(frame(egui::vec2(640.0, 400.0)), Some(expected));
        assert_eq!(frame(egui::vec2(840.0, 580.0)), None);
    }
}

#[test]
fn mounted_listing_keeps_filenames_visible_after_narrowing_the_window() {
    super::drag_tests::with_volume(|mv| {
        let name = "FileSysRedSea.HC.Z";
        let longest = "W".repeat(37);
        mv.img.add_file(name.as_bytes(), b"").unwrap();
        mv.img.add_file(longest.as_bytes(), b"").unwrap();
        let ctx = egui::Context::default();
        for (size, expected) in [
            (crate::DEFAULT_WINDOW, longest.as_str()),
            (crate::MIN_WINDOW, name),
        ] {
            let mut render = || {
                super::test_frame(
                    &ctx,
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ui| {
                        super::render_mounted(ui, mv);
                    },
                )
            };
            // Let egui measure the table and settle the resizable dividers.
            let _ = render();
            let output = render();
            let row = output
                .shapes
                .iter()
                .filter_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    text.galley
                        .text()
                        .ends_with(expected)
                        .then_some((text, shape.clip_rect))
                })
                .max_by(|(a, _), (b, _)| a.pos.x.total_cmp(&b.pos.x))
                .unwrap();
            let (text, clip) = row;
            assert!(
                text.pos.x > 160.0,
                "expected the listing, not just the tree"
            );
            assert_eq!(text.galley.rows.len(), 1);
            assert!(
                clip.expand(1.0).contains_rect(text.visual_bounding_rect()),
                "clipped {expected} at {size:?}: {:?} in {clip:?}",
                text.visual_bounding_rect()
            );
        }
    });
}
