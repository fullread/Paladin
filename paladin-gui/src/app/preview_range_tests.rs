use std::fs;

use eframe::egui;
use paladin_core::compression;

use super::{
    PaladinApp,
    clipboard_tests::frame,
    deleted_tests::press_key,
    dialog_tests::click_control,
    drag_tests::{with_mounted_volume, with_mounted_volume_of_size},
    preview_save_tests::{mounted, preview_file},
};
use crate::{
    panels::preview::{self, PREVIEW_BYTE_CAP},
    state::{AppState, MountedVolume, PendingAction, PreviewBytes, PreviewView},
};

fn window(mv: &MountedVolume) -> &PreviewBytes {
    let preview = mv.preview.as_ref().unwrap();
    if preview.show_expanded {
        preview.expanded.as_ref().unwrap().as_ref().unwrap()
    } else {
        &preview.stored
    }
}

fn window_mut(app: &mut PaladinApp) -> &mut PreviewBytes {
    let preview = mounted(app).preview.as_mut().unwrap();
    if preview.show_expanded {
        preview.expanded.as_mut().unwrap().as_mut().unwrap()
    } else {
        &mut preview.stored
    }
}

#[test]
fn listing_double_click_displays_the_read_error_until_a_successful_preview() {
    use super::{
        MenuAction, apply_menu_action, clipboard_tests::click, drag_ui_tests::entry_position,
    };

    with_mounted_volume(|mut mv| {
        let root = mv.current_dir_clus;
        mv.img.add_file(b"Note", b"readable contents").unwrap();
        let original = mv.img.read_sectors(root, 1).unwrap();
        let mut damaged = original.clone();
        let (slots, _) = damaged.as_chunks_mut::<{ paladin_core::DIR_ENTRY_SIZE }>();
        let note = slots
            .iter_mut()
            .find(|slot| paladin_core::DirEntry::parse(slot.as_slice()).unwrap().name == b"Note")
            .unwrap();
        note[40..48].copy_from_slice(&(-1_i64).to_le_bytes());
        mv.img.write_sectors(root, &damaged).unwrap();

        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        let output = frame(&mut app, &ctx, vec![]);
        let row = entry_position(&output, "Note", true);
        for _ in 0..2 {
            click(&mut app, &ctx, row, egui::PointerButton::Primary);
        }
        let output = frame(&mut app, &ctx, vec![]);
        let mv = mounted(&mut app);
        let note = mv.img.stat("/Note").unwrap();
        let reason = mv.img.read_file_prefix(&note, 1).unwrap_err();
        let expected = format!("Could not preview Note: {reason}");
        let painted = |output: &egui::FullOutput, text: &str| {
            output.shapes.iter().any(|shape|
            matches!(&shape.shape, egui::Shape::Text(shape) if shape.galley.text().contains(text))
        )
        };
        assert!(painted(&output, &expected));
        assert!(!painted(&output, "double-click a file to preview"));
        assert!(mv.preview.is_none());

        // Retrying the same selection exercises error clearing on success.
        mv.img.write_sectors(root, &original).unwrap();
        apply_menu_action(&mut app.state, MenuAction::PreviewFile);
        let output = frame(&mut app, &ctx, vec![]);
        assert!(!painted(&output, &expected));
        assert!(painted(&output, "readable contents"));
        assert!(mounted(&mut app).preview_error.is_none());
    });
}

fn edit_range(app: &mut PaladinApp, skip: &str, keep: &str) {
    let window = window_mut(app);
    window.skip_bytes = skip.into();
    window.max_bytes = keep.into();
}

fn assert_page(app: &mut PaladinApp, ctx: &egui::Context, current: usize, total: usize) {
    let status = format!("Page {current} of {total}");
    let output = frame(app, ctx, vec![]);
    assert!(
        output
            .shapes
            .iter()
            .any(|s| { matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == status) }),
        "expected {status}"
    );
}

fn type_page(app: &mut PaladinApp, ctx: &egui::Context, text: &str) {
    click_control(app, ctx, "Page number");
    frame(app, ctx, vec![egui::Event::Text(text.into())]);
}

const CTRL: egui::Modifiers = egui::Modifiers::CTRL.plus(egui::Modifiers::COMMAND);

fn g_events(modifiers: egui::Modifiers) -> Vec<egui::Event> {
    key_events(egui::Key::G, modifiers)
}

fn key_events(key: egui::Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    [true, false]
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        })
        .into()
}

#[test]
fn stored_and_expanded_windows_read_past_one_mib_and_clamp_to_the_cap_and_eof() {
    with_mounted_volume_of_size(2304, |mut mv| {
        let cap = PREVIEW_BYTE_CAP;
        let mut contents = vec![b'x'; cap + 128];
        contents[cap + 5..cap + 9].copy_from_slice(b"tail");
        contents[cap + 9] = 0xff;
        mv.img.add_file(b"Plain", &contents).unwrap();
        mv.img
            .add_file(b"Packed..Z", &compression::compress(&contents).unwrap())
            .unwrap();
        let image = fs::read(&mv.path).unwrap();
        for name in ["/Plain", "/Packed..Z"] {
            preview_file(&mut mv, name);
            assert_eq!(window(&mv).offset, 0);
            assert_eq!(window(&mv).bytes, contents[..cap]);
            for (skip, keep, expected_start, expected_end) in [
                (23, u64::MAX, 23, 23 + cap),
                ((cap + 5) as u64, 5, cap + 5, cap + 10),
                ((cap + 125) as u64, 9, cap + 125, cap + 128),
                (13, 0, 13, 13),
                (u64::MAX, u64::MAX, contents.len(), contents.len()),
            ] {
                preview::load_range(&mut mv, skip, keep).unwrap();
                let result = window(&mv);
                assert_eq!(result.total_size, contents.len() as u64, "{name}");
                assert_eq!(result.offset, expected_start as u64, "{name}");
                assert_eq!(
                    result.bytes,
                    contents[expected_start..expected_end],
                    "{name}"
                );
                if result.bytes.contains(&0xff) {
                    assert!(matches!(
                        mv.preview.as_ref().unwrap().view,
                        PreviewView::Hex
                    ));
                }
            }
        }
        assert_eq!(fs::read(&mv.path).unwrap(), image);
    });
}

#[test]
fn preview_controls_apply_ranges_to_each_tab_and_hex_rows_show_absolute_offsets() {
    with_mounted_volume(|mut mv| {
        let start = PREVIEW_BYTE_CAP + 5;
        let skip = start.to_string();
        let tail = b"beyond the first MiB";
        let mut contents = vec![0xff; start + tail.len()];
        contents[start..].copy_from_slice(tail);
        let archive = compression::compress(&contents).unwrap();
        mv.img.add_file(b"Report.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Report.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        for (hint, value) in [("0", skip.as_str()), ("Up to 1 MiB", "20")] {
            click_control(&mut app, &ctx, hint);
            frame(&mut app, &ctx, vec![egui::Event::Text(value.into())]);
        }
        // Delete at the end of an input belongs to the editor, even with a live file selected.
        press_key(&mut app, &ctx, egui::Key::Delete);
        assert!(mounted(&mut app).pending.is_none());
        let displayed = window(mounted(&mut app));
        assert_eq!(
            (displayed.offset, displayed.bytes.len()),
            (0, PREVIEW_BYTE_CAP)
        );
        click_control(&mut app, &ctx, "Apply");
        assert_eq!(window(mounted(&mut app)).bytes, tail);
        let output = frame(&mut app, &ctx, vec![]);
        for offset in ["00100005", "00100015"] {
            assert!(
                output.shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text().lines().any(|row| row.starts_with(offset)))
                }),
                "missing hex offset {offset}"
            );
        }

        click_control(&mut app, &ctx, "Save expanded…");
        assert!(matches!(&mounted(&mut app).pending,
            Some(PendingAction::SavePreview { skip_bytes, max_bytes, expanded: true, .. })
                if skip_bytes.is_empty() && max_bytes.is_empty()));
        click_control(&mut app, &ctx, "Cancel");
        click_control(&mut app, &ctx, "Stored archive");
        assert_eq!(window(mounted(&mut app)).bytes, archive);
        for (hint, value) in [("0", "3"), ("Up to 1 MiB", "6")] {
            click_control(&mut app, &ctx, hint);
            frame(&mut app, &ctx, vec![egui::Event::Text(value.into())]);
        }
        click_control(&mut app, &ctx, "Apply");
        assert_eq!(window(mounted(&mut app)).bytes, archive[3..9]);
        click_control(&mut app, &ctx, "Expanded");
        let expanded = window(mounted(&mut app));
        assert_eq!(
            (expanded.skip_bytes.as_str(), expanded.max_bytes.as_str()),
            (skip.as_str(), "20")
        );
        assert_eq!(expanded.bytes, tail);
    });
}

#[test]
fn invalid_preview_counts_keep_the_last_successful_range() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Notes", b"0123456789").unwrap();
        preview_file(&mut mv, "/Notes");
        preview::load_range(&mut mv, 3, 4).unwrap();
        let image = fs::read(&mv.path).unwrap();
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        for (skip, keep) in [("-1", ""), ("", "18446744073709551616")] {
            let preview = mounted(&mut app).preview.as_mut().unwrap();
            preview.stored.skip_bytes = skip.into();
            preview.stored.max_bytes = keep.into();
            click_control(&mut app, &ctx, "Apply");
            let displayed = window(mounted(&mut app));
            assert_eq!(displayed.offset, 3);
            assert_eq!(displayed.bytes, b"3456");
        }
        assert_eq!(fs::read(&mounted(&mut app).path).unwrap(), image);
    });
}

#[test]
fn paging_uses_the_applied_range_and_remembers_each_archive_tab() {
    with_mounted_volume(|mut mv| {
        let contents = b"abcdefghijklmnopqrstuvwx".repeat(2);
        let archive = compression::compress(&contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        let before = fs::read(&mv.path).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "3", "10");
        click_control(&mut app, &ctx, "Apply");
        for (skip, keep) in [("4", "10"), ("3", "11"), ("3", "-1")] {
            edit_range(&mut app, skip, keep);
            for button in ["First", "Previous", "Next", "Last"] {
                click_control(&mut app, &ctx, button);
                let displayed = window(mounted(&mut app));
                assert_eq!(displayed.bytes, contents[3..13]);
                assert_eq!(
                    (displayed.skip_bytes.as_str(), displayed.max_bytes.as_str()),
                    (skip, keep)
                );
            }
        }

        // Equivalent spellings keep paging available. The final page contains five bytes.
        edit_range(&mut app, "003", "010");
        for (button, start) in [
            ("Next", 13),
            ("Next", 23),
            ("Next", 33),
            ("Next", 43),
            ("Next", 43),
            ("Previous", 33),
        ] {
            click_control(&mut app, &ctx, button);
            let displayed = window(mounted(&mut app));
            assert_eq!(displayed.offset, start as u64);
            assert_eq!(displayed.skip_bytes, start.to_string());
            assert_eq!(displayed.max_bytes, "010");
            assert_eq!(
                displayed.bytes,
                contents[start..(start + 10).min(contents.len())]
            );
        }
        click_control(&mut app, &ctx, "Stored archive");
        edit_range(&mut app, "3", "7");
        click_control(&mut app, &ctx, "Apply");
        for (button, start) in [("Previous", 0), ("Previous", 0), ("Next", 7)] {
            click_control(&mut app, &ctx, button);
            let displayed = window(mounted(&mut app));
            assert_eq!(displayed.offset, start as u64);
            assert_eq!(displayed.skip_bytes, start.to_string());
            assert_eq!(displayed.bytes, archive[start..start + 7]);
        }
        click_control(&mut app, &ctx, "Expanded");
        assert_eq!(window(mounted(&mut app)).bytes, contents[33..43]);
        click_control(&mut app, &ctx, "Next");
        assert_eq!(window(mounted(&mut app)).bytes, contents[43..]);
        assert_eq!(fs::read(&mounted(&mut app).path).unwrap(), before);
    });
}

#[test]
fn preview_shortcuts_page_the_active_representation_at_its_applied_size() {
    use egui::Key::{End, Home, PageDown, PageUp};

    with_mounted_volume(|mut mv| {
        let contents = b"0123456789abcdefghijklmnopqrstuvwxy";
        let archive = compression::compress(contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "3", "010");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "3456789abc");
        // Shift+Home in selectable text extends the selection within this page.
        let selection = [true, false].map(|pressed| egui::Event::Key {
            key: Home,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        });
        frame(&mut app, &ctx, selection.into());
        assert_eq!(window(mounted(&mut app)).offset, 3);
        for (key, offset) in [
            (PageDown, 13),
            (PageUp, 3),
            (Home, 0),
            (PageUp, 0),
            (End, 30),
            (PageDown, 30),
        ] {
            press_key(&mut app, &ctx, key);
            let view = window(mounted(&mut app));
            assert_eq!(view.offset, offset as u64, "{key:?}");
            assert_eq!(
                view.bytes,
                contents[offset..(offset + 10).min(contents.len())]
            );
            assert_eq!(view.skip_bytes, offset.to_string());
            assert_eq!(view.max_bytes, "010");
        }
        assert_page(&mut app, &ctx, 4, 4);
        click_control(&mut app, &ctx, "Stored archive");
        edit_range(&mut app, "2", "4");
        click_control(&mut app, &ctx, "Apply");
        let last = (archive.len() - 1) / 4 * 4;
        for (key, offset) in [(PageDown, 6), (End, last), (PageUp, last - 4), (Home, 0)] {
            press_key(&mut app, &ctx, key);
            let view = window(mounted(&mut app));
            assert_eq!(view.offset, offset as u64, "{key:?}");
            assert_eq!(view.bytes, archive[offset..(offset + 4).min(archive.len())]);
        }
        click_control(&mut app, &ctx, "Expanded");
        assert_eq!(window(mounted(&mut app)).bytes, contents[30..]);
    });
}

#[test]
fn preview_shortcuts_respect_input_focus_unapplied_ranges_and_open_dialogs() {
    use egui::Key::{End, Home, PageDown, PageUp};

    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Plain", b"0123456789abcdefghij").unwrap();
        preview_file(&mut mv, "/Plain");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "3", "04");
        click_control(&mut app, &ctx, "Apply");
        for field in ["3", "04", "Page number"] {
            click_control(&mut app, &ctx, field);
            for key in [Home, End, PageDown, PageUp] {
                press_key(&mut app, &ctx, key);
                assert_eq!(window(mounted(&mut app)).offset, 3, "{key:?} in {field}");
            }
        }
        click_control(&mut app, &ctx, "Hex");
        edit_range(&mut app, "3", "5");
        press_key(&mut app, &ctx, PageDown);
        assert_eq!(window(mounted(&mut app)).bytes, b"3456");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "Save as…");
        assert!(matches!(
            mounted(&mut app).pending,
            Some(PendingAction::SavePreview { .. })
        ));
        press_key(&mut app, &ctx, End);
        assert_eq!(window(mounted(&mut app)).bytes, b"34567");
        click_control(&mut app, &ctx, "Cancel");
        assert!(mounted(&mut app).pending.is_none());
        frame(&mut app, &ctx, vec![]);
        press_key(&mut app, &ctx, PageDown);
        assert_eq!(window(mounted(&mut app)).bytes, b"89abc");

        click_control(&mut app, &ctx, "View");
        let menu = frame(&mut app, &ctx, vec![]);
        assert!(menu.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "Show deleted")
        }));
        press_key(&mut app, &ctx, Home);
        assert_eq!(window(mounted(&mut app)).offset, 8);
    });
}

#[test]
fn first_and_last_jump_to_zero_based_pages_in_each_archive_view() {
    with_mounted_volume(|mut mv| {
        let contents = b"abcdefghijklmnopqrstuvwx".repeat(2);
        let archive = compression::compress(&contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        let before = fs::read(&mv.path).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();

        // From 47, the last zero-based ten-byte page begins at 40 (a backward jump).
        edit_range(&mut app, "47", "010");
        click_control(&mut app, &ctx, "Apply");
        for (button, start) in [("Last", 40), ("First", 0), ("Last", 40)] {
            click_control(&mut app, &ctx, button);
            let displayed = window(mounted(&mut app));
            assert_eq!(displayed.bytes, contents[start..(start + 10).min(48)]);
            assert_eq!(displayed.skip_bytes, start.to_string());
            assert_eq!(displayed.max_bytes, "010");
        }
        click_control(&mut app, &ctx, "Stored archive");
        // For a one-byte page, the final stored byte is exactly one full page.
        edit_range(&mut app, &u64::MAX.to_string(), "1");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "Last");
        let stored = window(mounted(&mut app));
        assert_eq!(stored.bytes, archive[archive.len() - 1..]);
        assert_eq!(stored.skip_bytes, (archive.len() - 1).to_string());
        click_control(&mut app, &ctx, "First");
        assert_eq!(window(mounted(&mut app)).bytes, archive[..1]);
        click_control(&mut app, &ctx, "Expanded");
        assert_eq!(window(mounted(&mut app)).offset, 40);
        assert_eq!(window(mounted(&mut app)).bytes, contents[40..]);

        // Equal destinations leave equivalent draft spellings intact.
        edit_range(&mut app, "040", "008");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "Last");
        assert_eq!(window(mounted(&mut app)).skip_bytes, "040");
        assert_eq!(window(mounted(&mut app)).bytes, contents[40..48]);
        for button in ["First", "Last"] {
            edit_range(&mut app, "3", "64");
            click_control(&mut app, &ctx, "Apply");
            click_control(&mut app, &ctx, button);
            assert_eq!(window(mounted(&mut app)).bytes, contents);
            assert_eq!(window(mounted(&mut app)).skip_bytes, "0");
        }
        assert_eq!(fs::read(&mounted(&mut app).path).unwrap(), before);
    });
}

#[test]
fn ctrl_g_targets_the_active_archive_view_and_selects_the_existing_page_input() {
    with_mounted_volume(|mut mv| {
        let contents = b"0123456789abcdefghijklmnopqrstuvwxy";
        let archive = compression::compress(contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "", "03");
        click_control(&mut app, &ctx, "Apply");

        click_control(&mut app, &ctx, "03");
        let keep_field = ctx.memory(|m| m.focused()).unwrap();
        for extra in [
            egui::Modifiers::SHIFT,
            egui::Modifiers::ALT,
            egui::Modifiers::MAC_CMD,
        ] {
            frame(&mut app, &ctx, g_events(CTRL | extra));
            assert_eq!(ctx.memory(|m| m.focused()), Some(keep_field));
        }
        frame(&mut app, &ctx, g_events(CTRL));
        frame(&mut app, &ctx, vec![egui::Event::Text("99".into())]);
        assert_eq!(window(mounted(&mut app)).page_input, "99");
        let mac_command = egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND;
        frame(&mut app, &ctx, g_events(mac_command));
        frame(&mut app, &ctx, vec![egui::Event::Text("12".into())]);
        let expanded = window(mounted(&mut app));
        assert_eq!(expanded.page_input, "12");
        assert_eq!(expanded.bytes, contents[..3]);
        press_key(&mut app, &ctx, egui::Key::Enter);
        assert_page(&mut app, &ctx, 12, 12);
        assert_eq!(window(mounted(&mut app)).bytes, contents[33..]);
        assert_eq!(window(mounted(&mut app)).max_bytes, "03");

        click_control(&mut app, &ctx, "Stored archive");
        edit_range(&mut app, "", "5");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "5");
        // All three inputs may arrive together between redraws.
        let mut events = g_events(CTRL);
        events.push(egui::Event::Text("3".into()));
        events.extend(key_events(egui::Key::Enter, egui::Modifiers::NONE));
        frame(&mut app, &ctx, events);
        assert_eq!(window(mounted(&mut app)).max_bytes, "5");
        assert_eq!(window(mounted(&mut app)).bytes, archive[10..15]);
        assert_page(&mut app, &ctx, 3, archive.len().div_ceil(5));
        click_control(&mut app, &ctx, "Expanded");
        assert_page(&mut app, &ctx, 12, 12);
    });
}

#[test]
fn ctrl_g_leaves_focus_with_unapplied_range_edits_and_modal_fields() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Plain", b"0123456789").unwrap();
        preview_file(&mut mv, "/Plain");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "", "4");
        click_control(&mut app, &ctx, "Apply");
        edit_range(&mut app, "", "05");
        click_control(&mut app, &ctx, "05");
        frame(&mut app, &ctx, g_events(CTRL));
        frame(&mut app, &ctx, vec![egui::Event::Text("7".into())]);
        let view = window(mounted(&mut app));
        assert!(view.max_bytes.contains('7'));
        assert!(view.page_input.is_empty());
        assert_eq!(view.bytes, b"0123");

        edit_range(&mut app, "", "4");
        click_control(&mut app, &ctx, "Save as…");
        click_control(&mut app, &ctx, "All remaining bytes");
        frame(&mut app, &ctx, g_events(CTRL));
        frame(&mut app, &ctx, vec![egui::Event::Text("6".into())]);
        let mv = mounted(&mut app);
        assert!(matches!(&mv.pending,
            Some(PendingAction::SavePreview { max_bytes, .. }) if max_bytes == "6"));
        assert!(window(mv).page_input.is_empty());
    });
}

#[test]
fn escape_cancels_only_the_focused_page_draft_and_resumes_paging() {
    use egui::Key::{Enter, Escape, PageDown, PageUp};

    with_mounted_volume(|mut mv| {
        let contents = b"0123456789abcdefghijklmnopqrstuvwxy";
        let archive = compression::compress(contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "07", "04");
        click_control(&mut app, &ctx, "Apply");
        type_page(&mut app, &ctx, "4");
        click_control(&mut app, &ctx, "04");
        press_key(&mut app, &ctx, Escape);
        assert_eq!(window(mounted(&mut app)).page_input, "4");

        click_control(&mut app, &ctx, "Stored archive");
        edit_range(&mut app, "03", "5");
        click_control(&mut app, &ctx, "Apply");
        type_page(&mut app, &ctx, "bad");
        press_key(&mut app, &ctx, Escape);
        let stored = window(mounted(&mut app));
        assert!(stored.page_input.is_empty());
        assert_eq!(stored.offset, 3);
        assert_eq!(stored.bytes, archive[3..8]);
        assert_eq!(stored.skip_bytes, "03");
        press_key(&mut app, &ctx, PageDown);
        assert_eq!(window(mounted(&mut app)).bytes, archive[8..13]);

        click_control(&mut app, &ctx, "Expanded");
        assert_eq!(window(mounted(&mut app)).page_input, "4");
        frame(&mut app, &ctx, g_events(CTRL));
        // A following Enter in the same frame must not submit the cancelled draft.
        let mut events = key_events(Escape, egui::Modifiers::NONE);
        events.extend(key_events(Enter, egui::Modifiers::NONE));
        frame(&mut app, &ctx, events);
        let expanded = window(mounted(&mut app));
        assert!(expanded.page_input.is_empty());
        assert_eq!(expanded.offset, 7);
        assert_eq!(expanded.bytes, contents[7..11]);
        assert_eq!(expanded.skip_bytes, "07");
        assert_eq!(expanded.max_bytes, "04");
        press_key(&mut app, &ctx, PageUp);
        assert_eq!(window(mounted(&mut app)).bytes, contents[3..7]);
    });
}

#[test]
fn go_to_page_aligns_unaligned_ranges_and_uses_each_views_page_count() {
    with_mounted_volume(|mut mv| {
        let contents = b"0123456789abcdefghijklmnopqrstuvwxy";
        let archive = compression::compress(contents).unwrap();
        mv.img.add_file(b"Sample.TXT.Z", &archive).unwrap();
        let before = fs::read(&mv.path).unwrap();
        preview_file(&mut mv, "/Sample.TXT.Z");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        assert_page(&mut app, &ctx, 1, 1);
        edit_range(&mut app, "13", "010");
        click_control(&mut app, &ctx, "Apply");
        assert_page(&mut app, &ctx, 2, 4);
        type_page(&mut app, &ctx, "2");
        press_key(&mut app, &ctx, egui::Key::Enter);
        let displayed = window(mounted(&mut app));
        assert_eq!(displayed.bytes, contents[10..20]);
        assert_eq!(displayed.skip_bytes, "10");
        assert_eq!(displayed.max_bytes, "010");
        assert!(displayed.page_input.is_empty());

        type_page(&mut app, &ctx, "4");
        click_control(&mut app, &ctx, "Go");
        assert_page(&mut app, &ctx, 4, 4);
        assert_eq!(window(mounted(&mut app)).bytes, contents[30..]);
        type_page(&mut app, &ctx, "1");
        click_control(&mut app, &ctx, "Stored archive");
        assert_page(&mut app, &ctx, 1, 1);
        assert!(window(mounted(&mut app)).page_input.is_empty());

        // A skip past EOF still permits a jump to the final page's first byte.
        edit_range(&mut app, &u64::MAX.to_string(), "1");
        click_control(&mut app, &ctx, "Apply");
        assert_page(&mut app, &ctx, archive.len(), archive.len());
        assert!(window(mounted(&mut app)).bytes.is_empty());
        type_page(&mut app, &ctx, &archive.len().to_string());
        click_control(&mut app, &ctx, "Go");
        assert_eq!(
            window(mounted(&mut app)).bytes,
            archive[archive.len() - 1..]
        );
        click_control(&mut app, &ctx, "Expanded");
        assert_page(&mut app, &ctx, 4, 4);
        assert_eq!(window(mounted(&mut app)).page_input, "1");
        click_control(&mut app, &ctx, "Go");
        assert_eq!(window(mounted(&mut app)).bytes, contents[..10]);
        assert_page(&mut app, &ctx, 1, 4);
        assert_eq!(fs::read(&mounted(&mut app).path).unwrap(), before);
    });
}

#[test]
fn go_to_page_rejects_invalid_pages_and_waits_for_range_edits_to_be_applied() {
    with_mounted_volume(|mut mv| {
        mv.img.add_file(b"Plain", b"abcdef").unwrap();
        preview_file(&mut mv, "/Plain");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        edit_range(&mut app, "0", "2");
        click_control(&mut app, &ctx, "Apply");
        for invalid in ["", "0", "-2", "x", "4", "18446744073709551616"] {
            window_mut(&mut app).page_input = invalid.into();
            click_control(&mut app, &ctx, "Go");
            assert_eq!(window(mounted(&mut app)).bytes, b"ab");
            assert_eq!(window(mounted(&mut app)).page_input, invalid);
            assert_page(&mut app, &ctx, 1, 3);
        }
        // Invalid direct input does not interfere with ordinary navigation.
        click_control(&mut app, &ctx, "Next");
        assert_page(&mut app, &ctx, 2, 3);
        assert!(window(mounted(&mut app)).page_input.is_empty());
        type_page(&mut app, &ctx, "1");
        edit_range(&mut app, "2", "3");
        click_control(&mut app, &ctx, "Go");
        assert_eq!(window(mounted(&mut app)).bytes, b"cd");
        assert_eq!(window(mounted(&mut app)).page_input, "1");
        assert_page(&mut app, &ctx, 2, 3);
        click_control(&mut app, &ctx, "Apply");
        assert_page(&mut app, &ctx, 1, 2);
        assert!(window(mounted(&mut app)).page_input.is_empty());
    });
}

#[test]
fn paging_handles_default_capped_zero_and_past_eof_ranges() {
    with_mounted_volume_of_size(2304, |mut mv| {
        let cap = PREVIEW_BYTE_CAP;
        let mut contents = vec![0xff; cap + 4];
        contents[cap..].copy_from_slice(b"tail");
        mv.img.add_file(b"Plain", &contents).unwrap();
        preview_file(&mut mv, "/Plain");
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        assert_page(&mut app, &ctx, 1, 2);
        click_control(&mut app, &ctx, "Previous");
        assert!(window(mounted(&mut app)).skip_bytes.is_empty());
        click_control(&mut app, &ctx, "Next");
        let displayed = window(mounted(&mut app));
        assert_eq!(displayed.bytes, b"tail");
        assert_eq!(displayed.skip_bytes, cap.to_string());
        assert!(displayed.max_bytes.is_empty());
        click_control(&mut app, &ctx, "Previous");
        assert_eq!(window(mounted(&mut app)).offset, 0);
        assert_eq!(window(mounted(&mut app)).bytes.len(), cap);

        // Both numbers are larger than the display window and remain valid drafts after Apply.
        let max = u64::MAX.to_string();
        edit_range(&mut app, &max, &max);
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "Next");
        assert_page(&mut app, &ctx, 2, 2);
        let displayed = window(mounted(&mut app));
        assert_eq!(displayed.offset, contents.len() as u64);
        assert_eq!(displayed.skip_bytes, max);
        assert!(displayed.bytes.is_empty());
        click_control(&mut app, &ctx, "Previous");
        let displayed = window(mounted(&mut app));
        assert_eq!(displayed.skip_bytes, "4");
        assert_eq!(displayed.max_bytes, max);
        assert_eq!(displayed.bytes.len(), cap);
        assert_eq!(displayed.bytes, contents[4..]);
        click_control(&mut app, &ctx, "Last");
        assert_eq!(window(mounted(&mut app)).skip_bytes, cap.to_string());
        assert_eq!(window(mounted(&mut app)).bytes, b"tail");
        click_control(&mut app, &ctx, "First");
        assert_eq!(window(mounted(&mut app)).bytes, contents[..cap]);

        edit_range(&mut app, &cap.to_string(), "4");
        click_control(&mut app, &ctx, "Apply");
        click_control(&mut app, &ctx, "Next");
        assert_eq!(window(mounted(&mut app)).bytes, b"tail");

        edit_range(&mut app, "2", "0");
        click_control(&mut app, &ctx, "Apply");
        assert_page(&mut app, &ctx, 0, 0);
        window_mut(&mut app).page_input = "1".into();
        for button in ["First", "Previous", "Next", "Last", "Go"] {
            click_control(&mut app, &ctx, button);
            let displayed = window(mounted(&mut app));
            assert_eq!(displayed.offset, 2);
            assert!(displayed.bytes.is_empty());
            assert_eq!(displayed.skip_bytes, "2");
        }
        let mv = mounted(&mut app);
        mv.img.add_file(b"Empty", b"").unwrap();
        preview_file(mv, "/Empty");
        assert_page(&mut app, &ctx, 0, 0);
        window_mut(&mut app).page_input = "1".into();
        for button in ["First", "Previous", "Next", "Last", "Go"] {
            click_control(&mut app, &ctx, button);
            assert!(window(mounted(&mut app)).skip_bytes.is_empty());
        }
    });
}

#[test]
fn a_damaged_late_code_keeps_the_previous_window_and_the_archive_inspectable() {
    with_mounted_volume(|mut mv| {
        let contents = vec![b'x'; PREVIEW_BYTE_CAP + 4096];
        let mut archive = compression::compress(&contents).unwrap();
        archive.pop();
        let packed = i64::try_from(archive.len()).unwrap();
        archive[..8].copy_from_slice(&packed.to_le_bytes());
        mv.img.add_file(b"Damaged.TXT.Z", &archive).unwrap();
        preview_file(&mut mv, "/Damaged.TXT.Z");
        assert!(mv.preview.as_ref().unwrap().show_expanded);
        mv.preview.as_mut().unwrap().view = PreviewView::Hex;
        let mut app = PaladinApp {
            state: AppState::Mounted(Box::new(mv)),
        };
        let ctx = egui::Context::default();
        for button in ["Next", "Last", "Go"] {
            click_control(&mut app, &ctx, "Apply");
            assert!(window(mounted(&mut app)).range_error.is_none());
            if button == "Go" {
                type_page(&mut app, &ctx, "2");
            }
            click_control(&mut app, &ctx, button);
            let previous = window(mounted(&mut app));
            assert!(previous.range_error.is_some());
            assert!(previous.skip_bytes.is_empty() && previous.max_bytes.is_empty());
            assert_eq!(previous.offset, 0);
            assert_eq!(previous.bytes.len(), PREVIEW_BYTE_CAP);
            if button == "Go" {
                assert_eq!(previous.page_input, "2");
                assert_page(&mut app, &ctx, 1, 2);
            }
        }
        let mv = mounted(&mut app);
        preview::load_range(mv, 17, 8).unwrap();
        assert!(preview::load_range(mv, u64::MAX, 0).is_err());
        let previous = window(mv);
        assert_eq!(
            (previous.offset, previous.bytes.as_slice()),
            (17, &contents[17..25])
        );
        mv.preview.as_mut().unwrap().show_expanded = false;
        preview::load_range(mv, 12, 16).unwrap();
        assert_eq!(window(mv).bytes, archive[12..28]);
    });
}
