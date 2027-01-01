use std::time::{Duration, Instant};

use eframe::{App, egui};
use paladin_core::compression;

use super::{
    PaladinApp,
    clipboard_tests::{click, frame},
    deleted_tests::press_key,
    dialog_tests::click_control,
    drag_tests::with_mounted_volume,
    preview_save_tests::mounted,
};
use crate::state::{AppState, PendingAction};

fn send_input(app: &mut PaladinApp, ctx: &egui::Context, input: egui::RawInput) {
    let _ = super::test_frame(ctx, input, |ui| {
        app.ui(ui, &mut eframe::Frame::_new_kittest())
    });
}

fn ctrl_key(app: &mut PaladinApp, ctx: &egui::Context, key: egui::Key) {
    let modifiers = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
    let key_event = |pressed| egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    send_input(
        app,
        ctx,
        egui::RawInput {
            events: vec![
                egui::Event::ModifiersChanged(modifiers),
                key_event(true),
                key_event(false),
                egui::Event::ModifiersChanged(egui::Modifiers::NONE),
            ],
            ..Default::default()
        },
    );
}

fn wait_for_label(app: &mut PaladinApp, ctx: &egui::Context, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = frame(app, ctx, vec![]);
        if output.shapes.iter().any(
            |shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label),
        ) {
            return;
        }
        if Instant::now() >= deadline {
            let labels: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                })
                .collect();
            panic!("Find did not show {label:?}. Visible labels: {labels:?}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open_find(app: &mut PaladinApp, ctx: &egui::Context) {
    frame(app, ctx, vec![]);
    ctrl_key(app, ctx, egui::Key::F);
    wait_for_label(app, ctx, "Find in Volume");
    frame(app, ctx, vec![]);
    assert_eq!(
        ctx.memory(|memory| memory.focused()),
        Some(egui::Id::unique("find_volume_pattern")),
        "Ctrl+F should focus the filename pattern"
    );
}

fn double_click_result(app: &mut PaladinApp, ctx: &egui::Context, path: &str) {
    // egui counts successive clicks by time, including clicks on other controls.
    // Advance beyond the preceding Search click before clicking the same row twice.
    let time = ctx.input(|input| input.time) + 1.0;
    send_input(
        app,
        ctx,
        egui::RawInput {
            time: Some(time),
            ..Default::default()
        },
    );
    let output = frame(app, ctx, vec![]);
    let pos = output
        .shapes
        .iter()
        .find_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else {
                return None;
            };
            text.galley
                .text()
                .ends_with(path)
                .then(|| text.visual_bounding_rect().center())
        })
        .unwrap_or_else(|| panic!("missing result {path}"));
    click(app, ctx, pos, egui::PointerButton::Primary);
    assert!(matches!(mounted(app).pending, Some(PendingAction::Find(_))));
    click(app, ctx, pos, egui::PointerButton::Primary);
    frame(app, ctx, vec![]);
    assert!(mounted(app).pending.is_none());
}

#[test]
fn ctrl_f_scopes_filename_patterns_and_opens_a_compressed_result_in_its_parent() {
    with_mounted_volume(|mut mv| {
        let docs = mv.img.mkdir(b"Docs").unwrap();
        let src = mv.img.mkdir_in(docs, b"Source").unwrap();
        let archive = compression::compress(b"the expanded source").unwrap();
        mv.img
            .add_file_in(src, b"Book.HC.Z", b"former contents")
            .unwrap();
        mv.img.delete_in(src, b"Book.HC.Z").unwrap();
        mv.img.add_file_in(src, b"Book.HC.Z", &archive).unwrap();
        mv.img.add_file_in(src, b"Booklet.HC.Z", &archive).unwrap();
        mv.img.add_file(b"Book.HC.Z", &archive).unwrap();
        mv.show_deleted = true;
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();

        open_find(&mut app, &ctx);
        frame(&mut app, &ctx, vec![egui::Event::Text("b??k.hc.*".into())]);
        let scope = ctx
            .read_response(egui::Id::unique("find_volume_scope"))
            .unwrap()
            .rect
            .center();
        click(&mut app, &ctx, scope, egui::PointerButton::Primary);
        ctrl_key(&mut app, &ctx, egui::Key::A);
        frame(&mut app, &ctx, vec![egui::Event::Text("/Docs".into())]);
        press_key(&mut app, &ctx, egui::Key::Enter);
        wait_for_label(&mut app, &ctx, "No matches");
        click_control(&mut app, &ctx, "Ignore case");
        click_control(&mut app, &ctx, "Search");
        wait_for_label(&mut app, &ctx, "1 match");
        double_click_result(&mut app, &ctx, "/Docs/Source/Book.HC.Z");

        let mv = mounted(&mut app);
        assert_eq!(mv.current_dir_clus, src);
        assert_eq!(
            mv.breadcrumbs
                .iter()
                .map(|crumb| crumb.name.as_slice())
                .collect::<Vec<_>>(),
            [b"/".as_slice(), b"Docs", b"Source"]
        );
        let selected = mv.selected_target().unwrap().entry;
        assert_eq!(selected.name, b"Book.HC.Z");
        assert!(!selected.attr.is_dir());
        let preview = mv.preview.as_ref().unwrap();
        assert_eq!(preview.entry, selected);
        assert!(preview.show_expanded);
        assert_eq!(
            preview.expanded.as_ref().unwrap().as_ref().unwrap().bytes,
            b"the expanded source"
        );
    });
}

#[test]
fn opening_a_directory_result_selects_it_in_its_parent_and_clears_the_previous_preview() {
    with_mounted_volume(|mut mv| {
        let docs = mv.img.mkdir(b"Docs").unwrap();
        mv.img.mkdir_in(docs, b"References").unwrap();
        mv.img.add_file(b"Readme", b"previous preview").unwrap();
        super::preview_save_tests::preview_file(&mut mv, "/Readme");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        click_control(&mut app, &ctx, "Edit");
        click_control(&mut app, &ctx, "Find in Volume…");
        wait_for_label(&mut app, &ctx, "Find in Volume");
        frame(&mut app, &ctx, vec![egui::Event::Text("Ref*".into())]);
        press_key(&mut app, &ctx, egui::Key::Enter);
        wait_for_label(&mut app, &ctx, "1 match");
        double_click_result(&mut app, &ctx, "/Docs/References");

        let mv = mounted(&mut app);
        assert_eq!(mv.current_dir_clus, docs);
        assert_eq!(mv.breadcrumbs.last().unwrap().name, b"Docs");
        let selected = mv.selected_target().unwrap().entry;
        assert_eq!(selected.name, b"References");
        assert!(selected.attr.is_dir());
        assert!(mv.preview.is_none());
    });
}

#[test]
fn read_only_find_opens_a_fresh_hit_after_an_editor_relocates_the_root() {
    super::drag_tests::with_test_image(|path| {
        let mut editor = super::mount_image(path.to_owned(), 0).unwrap();
        for name in [b"a", b"b", b"c", b"d", b"e"] {
            editor.img.add_file(name, name).unwrap();
        }
        let old_root = editor.img.boot().root_clus;
        let volume = super::mount_image_with_mode(path.to_owned(), 0, true).unwrap();
        editor.img.add_file(b"sixth", b"fresh bytes").unwrap();
        let new_root = editor.img.boot().root_clus;
        assert_ne!(new_root, old_root);
        let usage = paladin_core::verify::space_usage(&mut editor.img).unwrap();
        let space_label = format!(
            "Free {}  ·  Largest run {}",
            super::verify::size(usage.free_bytes),
            super::verify::size(usage.largest_free_extent_bytes)
        );
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(volume)),
        };
        let ctx = egui::Context::default();
        open_find(&mut app, &ctx);
        frame(&mut app, &ctx, vec![egui::Event::Text("sixth".into())]);
        press_key(&mut app, &ctx, egui::Key::Enter);
        wait_for_label(&mut app, &ctx, "I/O error: image is open for editing");
        drop(editor);
        click_control(&mut app, &ctx, "Search");
        wait_for_label(&mut app, &ctx, "1 match");
        double_click_result(&mut app, &ctx, "/sixth");
        let mv = mounted(&mut app);
        assert_eq!(mv.img.boot().root_clus, new_root);
        assert_eq!(mv.current_dir_clus, new_root);
        assert_eq!(mv.breadcrumbs[0].clus, new_root);
        assert_eq!(mv.selected_target().unwrap().entry.name, b"sixth");
        assert_eq!(mv.preview.as_ref().unwrap().stored.bytes, b"fresh bytes");
        // Let the independent bitmap refresh finish, then check that the new
        // browsing handle allows another editor.
        wait_for_label(&mut app, &ctx, &space_label);
        super::mount_image(path.to_owned(), 0).unwrap();
    });
}
