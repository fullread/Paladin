use eframe::egui::{self, Event, FullOutput, Pos2};

use super::{apply_pending_drop, drag_tests::with_volume, render_mounted};
use crate::state::MountedVolume;

fn frame(ctx: &egui::Context, mv: &mut MountedVolume, events: Vec<Event>) -> FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2(1200.0, 720.0),
        )),
        events,
        ..Default::default()
    };
    let output = super::test_frame(ctx, input, |ui| {
        render_mounted(ui, mv);
    });
    apply_pending_drop(mv);
    output
}

// Use the actual painted filename, including its icon, to hit the text
// that a user would grab. This also catches child labels swallowing the
// pointer before the tree node or table row can start a drag.
pub(super) fn entry_position(output: &FullOutput, name: &str, in_listing: bool) -> Pos2 {
    let suffix = format!("  {name}");
    let mut positions: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| {
            let egui::Shape::Text(text) = &shape.shape else {
                return None;
            };
            text.galley
                .text()
                .ends_with(&suffix)
                .then(|| text.visual_bounding_rect().center())
        })
        .collect();
    // A named row displayed by both panels has its tree occurrence on the left.
    positions.sort_by(|a, b| a.x.total_cmp(&b.x));
    let pos = if in_listing {
        positions.last()
    } else {
        positions.first()
    };
    *pos.unwrap_or_else(|| panic!("no visible label for {name}"))
}

fn button(pos: Pos2, pressed: bool) -> Event {
    button_with_modifiers(pos, pressed, egui::Modifiers::NONE)
}

fn button_with_modifiers(pos: Pos2, pressed: bool, modifiers: egui::Modifiers) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers,
    }
}

#[test]
fn compare_menu_targets_the_clicked_folder_in_both_panels_and_mount_modes() {
    use super::MenuAction;
    use crate::state::BreadcrumbEntry;

    for read_only in [true, false] {
        with_volume(|mv| {
            mv.img.add_file(b"First", b"other selection").unwrap();
            let target = mv.img.mkdir(b"Target").unwrap();
            mv.read_only = read_only;
            // Exercise the actual popup without opening an OS folder picker.
            for (name, listing) in [("Target", true), ("Target", false), ("/", false)] {
                if name == "/" {
                    mv.current_dir_clus = target;
                    mv.breadcrumbs.push(BreadcrumbEntry {
                        name: "Target".into(),
                        clus: target,
                    });
                    mv.clear_selection();
                } else {
                    super::dialog_tests::select(mv, b"First");
                }
                let ctx = egui::Context::default();
                frame(&ctx, mv, vec![]);
                let output = frame(&ctx, mv, vec![]);
                let row = entry_position(&output, name, listing);
                for pressed in [true, false] {
                    let event = Event::PointerButton {
                        pos: row,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    };
                    frame(&ctx, mv, vec![Event::PointerMoved(row), event]);
                }
                let output = frame(&ctx, mv, vec![]);
                let item = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text)
                            if text.galley.text() == "Compare with host folder…" =>
                        {
                            Some(text.visual_bounding_rect().center())
                        }
                        _ => None,
                    })
                    .expect("folder context menu offers comparison");
                frame(
                    &ctx,
                    mv,
                    vec![Event::PointerMoved(item), button(item, true)],
                );
                frame(&ctx, mv, vec![button(item, false)]);
                if name == "/" {
                    assert!(matches!(
                        mv.pending_panel_action.take(),
                        Some(MenuAction::CompareRoot)
                    ));
                    assert_eq!(mv.current_dir_clus, target);
                } else {
                    assert!(matches!(
                        mv.pending_panel_action.take(),
                        Some(MenuAction::CompareFolder)
                    ));
                    assert_eq!(mv.selected_target().unwrap().entry.clus, target);
                }
            }
        });
    }
}

fn drag(ctx: &egui::Context, mv: &mut MountedVolume, from: Pos2, to: Pos2) {
    frame(ctx, mv, vec![Event::PointerMoved(from), button(from, true)]);
    frame(
        ctx,
        mv,
        vec![Event::PointerMoved(from + egui::vec2(14.0, 0.0))],
    );
    frame(ctx, mv, vec![Event::PointerMoved(to)]);
    assert!(
        egui::DragAndDrop::has_any_payload(ctx),
        "dragging the label did not start a drag"
    );
    frame(ctx, mv, vec![button(to, false)]);
}

// Give the earlier live record the selected file's exact name, preserving
// both slots and their distinct contents. Both fixture names are four bytes.
pub(super) fn duplicate_note(mv: &mut MountedVolume) {
    let root = mv.current_dir_clus;
    let mut body = mv.img.read_sectors(root, 1).unwrap();
    let (slots, _) = body.as_chunks_mut::<{ paladin_core::DIR_ENTRY_SIZE }>();
    let other = slots
        .iter_mut()
        .find(|slot| paladin_core::DirEntry::parse(slot.as_slice()).unwrap().name == b"Else")
        .unwrap();
    other[2..6].copy_from_slice(b"Note");
    mv.img.write_sectors(root, &body).unwrap();
}

#[test]
fn drag_rechecks_the_grabbed_slot_before_moving_a_duplicate_live_name() {
    for from_listing in [true, false] {
        with_volume(|mv| {
            let root = mv.current_dir_clus;
            mv.img.mkdir(b"Inbox").unwrap();
            mv.img.add_file(b"Old", b"tombstone").unwrap();
            mv.img.delete(b"Old").unwrap();
            mv.img.add_file(b"Else", b"first record").unwrap();
            mv.img.add_file(b"Note", b"second record").unwrap();
            let expected = super::drag_tests::source(mv, root, b"Note");
            let ctx = egui::Context::default();
            frame(&ctx, mv, vec![]);
            let output = frame(&ctx, mv, vec![]);
            let from = entry_position(&output, "Note", from_listing);
            let to = entry_position(&output, "Inbox", !from_listing);
            frame(
                &ctx,
                mv,
                vec![Event::PointerMoved(from), button(from, true)],
            );
            frame(
                &ctx,
                mv,
                vec![Event::PointerMoved(from + egui::vec2(14.0, 0.0))],
            );
            let captured = egui::DragAndDrop::payload::<crate::state::EntrySource>(&ctx).unwrap();
            assert!(*captured == expected);

            duplicate_note(mv);
            let before = std::fs::read(&mv.path).unwrap();
            frame(&ctx, mv, vec![Event::PointerMoved(to)]);
            frame(&ctx, mv, vec![button(to, false)]);
            assert!(
                matches!(&mv.pending, Some(crate::state::PendingAction::DropResult { results })
                if matches!(results.as_slice(), [(_, Err(error))] if error.contains("ambiguous")))
            );
            assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        });
    }
}

#[test]
fn drag_across_tree_listing_and_back_to_root() {
    with_volume(|mv| {
        let folder = mv.img.mkdir(b"Inbox").unwrap();
        mv.img.add_file(b"Report", b"payload").unwrap();
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.interaction.selectable_labels = true);
        frame(&ctx, mv, vec![]);
        let output = frame(&ctx, mv, vec![]);
        let from_tree = entry_position(&output, "Report", false);
        let to_listing = entry_position(&output, "Inbox", true);
        assert!(to_listing.x > entry_position(&output, "Inbox", false).x);
        drag(&ctx, mv, from_tree, to_listing);
        assert_eq!(mv.img.open("/Inbox/Report").unwrap(), b"payload");
        assert!(mv.img.stat("/Report").is_err());

        // Navigate by an ordinary click, then grab the filename from
        // the listing and drop it on the tree's root label.
        let output = frame(&ctx, mv, vec![]);
        let dir = entry_position(&output, "Inbox", false);
        frame(&ctx, mv, vec![Event::PointerMoved(dir), button(dir, true)]);
        frame(&ctx, mv, vec![button(dir, false)]);
        assert_eq!(mv.current_dir_clus, folder);
        let output = frame(&ctx, mv, vec![]);
        // The tree folder stays collapsed; Report now appears only in the listing.
        let file = entry_position(&output, "Report", true);
        let root = entry_position(&output, "/", false);
        drag(&ctx, mv, file, root);
        assert_eq!(mv.img.open("/Report").unwrap(), b"payload");
        assert!(mv.img.stat("/Inbox/Report").is_err());
    });
}

#[test]
fn drag_folder_onto_folder_in_tree() {
    with_volume(|mv| {
        let archive = mv.img.mkdir(b"Archive").unwrap();
        mv.img.add_file_in(archive, b"note", b"data").unwrap();
        mv.img.mkdir(b"Inbox").unwrap();
        let ctx = egui::Context::default();
        frame(&ctx, mv, vec![]);
        let output = frame(&ctx, mv, vec![]);
        let source = entry_position(&output, "Archive", false);
        let destination = entry_position(&output, "Inbox", false);
        drag(&ctx, mv, source, destination);
        assert_eq!(mv.img.open("/Inbox/Archive/note").unwrap(), b"data");
        assert!(mv.img.stat("/Archive").is_err());
    });
}

#[test]
fn drop_onto_stale_dotdot_moves_file_to_live_parent() {
    use paladin_core::{DIR_ENTRY_SIZE, DirEntry, SECTOR_SIZE};
    const CLUSTER_FIELD: std::ops::Range<usize> = 40..48;

    with_volume(|mv| {
        let parent = mv.img.mkdir(b"Parent").unwrap();
        let child = mv.img.mkdir_in(parent, b"Child").unwrap();
        mv.img.add_file_in(child, b"Report", b"payload").unwrap();

        // A file now owns the former parent sector, which still contains a
        // readable directory with room for another entry.
        mv.img
            .add_file(b"former-parent", &[0; SECTOR_SIZE])
            .unwrap();
        let former = mv.img.stat("/former-parent").unwrap().clus;
        let mut former_body = mv.img.read_sectors(parent, 1).unwrap();
        former_body[CLUSTER_FIELD].copy_from_slice(&former.to_le_bytes());
        mv.img.write_sectors(former, &former_body).unwrap();
        let mut child_body = mv.img.read_sectors(child, 1).unwrap();
        let dotdot = &mut child_body[DIR_ENTRY_SIZE..2 * DIR_ENTRY_SIZE];
        assert_eq!(DirEntry::parse(dotdot).unwrap().name, b"..");
        dotdot[CLUSTER_FIELD].copy_from_slice(&former.to_le_bytes());
        mv.img.write_sectors(child, &child_body).unwrap();

        let ctx = egui::Context::default();
        frame(&ctx, mv, vec![]);
        for name in ["Parent", "Child"] {
            let output = frame(&ctx, mv, vec![]);
            let pos = entry_position(&output, name, true);
            frame(&ctx, mv, vec![Event::PointerMoved(pos), button(pos, true)]);
            frame(&ctx, mv, vec![button(pos, false)]);
        }
        assert_eq!(mv.current_dir_clus, child);
        let output = frame(&ctx, mv, vec![]);
        let file = entry_position(&output, "Report", true);
        let up = entry_position(&output, "..", true);
        drag(&ctx, mv, file, up);

        assert_eq!(mv.img.open("/Parent/Report").unwrap(), b"payload");
        assert!(mv.img.stat("/Parent/Child/Report").is_err());
        assert_eq!(mv.img.open("/former-parent").unwrap(), former_body);
        assert_eq!(mv.current_dir_clus, child);
    });
}

#[test]
fn parent_pointer_is_navigation_only() {
    with_volume(|mv| {
        let folder = mv.img.mkdir(b"Docs").unwrap();
        let root = mv.current_dir_clus;
        let ctx = egui::Context::default();
        frame(&ctx, mv, vec![]);
        let output = frame(&ctx, mv, vec![]);
        let dir = entry_position(&output, "Docs", true);
        frame(&ctx, mv, vec![Event::PointerMoved(dir), button(dir, true)]);
        frame(&ctx, mv, vec![button(dir, false)]);
        assert_eq!(mv.current_dir_clus, folder);
        let output = frame(&ctx, mv, vec![]);
        let parent = entry_position(&output, "..", true);
        let root_label = entry_position(&output, "/", false);
        let before = std::fs::read(&mv.path).unwrap();
        frame(
            &ctx,
            mv,
            vec![Event::PointerMoved(parent), button(parent, true)],
        );
        frame(&ctx, mv, vec![Event::PointerMoved(root_label)]);
        assert!(!egui::DragAndDrop::has_any_payload(&ctx));
        frame(&ctx, mv, vec![button(root_label, false)]);
        assert_eq!(std::fs::read(&mv.path).unwrap(), before);
        frame(
            &ctx,
            mv,
            vec![Event::PointerMoved(parent), button(parent, true)],
        );
        frame(&ctx, mv, vec![button(parent, false)]);
        assert_eq!(mv.current_dir_clus, root);
    });
}

#[test]
fn alt_drag_filename_keeps_text_available_for_copy() {
    with_volume(|mv| {
        let name = "Quarterly_Report";
        mv.img.add_file(name.as_bytes(), b"payload").unwrap();
        let ctx = egui::Context::default();
        frame(&ctx, mv, vec![]);
        let output = frame(&ctx, mv, vec![]);
        let start = entry_position(&output, name, true);
        let end = start + egui::vec2(30.0, 0.0);
        let alt = egui::Modifiers::ALT;
        frame(
            &ctx,
            mv,
            vec![Event::ModifiersChanged(alt), Event::PointerMoved(start)],
        );
        frame(&ctx, mv, vec![button_with_modifiers(start, true, alt)]);
        frame(&ctx, mv, vec![Event::PointerMoved(end)]);
        assert!(!egui::DragAndDrop::has_any_payload(&ctx));
        frame(&ctx, mv, vec![button_with_modifiers(end, false, alt)]);
        // Release Alt before pressing Ctrl+C.
        frame(
            &ctx,
            mv,
            vec![Event::ModifiersChanged(egui::Modifiers::NONE)],
        );
        let output = frame(&ctx, mv, vec![Event::Copy]);
        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if !text.is_empty() && name.contains(text))
        }), "no filename text reached the host clipboard");
    });
}

#[test]
fn tree_reads_each_expanded_directory_once_and_highlights_the_selected_file() {
    with_volume(|mv| {
        let root = mv.current_dir_clus;
        mv.img.add_file(b"RootNote", b"root").unwrap();
        let folder = mv.img.mkdir(b"Docs").unwrap();
        mv.img.add_file_in(folder, b"Note", b"old").unwrap();
        mv.img.delete_in(folder, b"Note").unwrap();
        mv.img.add_file_in(folder, b"Note", b"new").unwrap();
        mv.img.add_file_in(folder, b"Sibling", b"sibling").unwrap();
        mv.img.mkdir_in(folder, b"Closed").unwrap();
        mv.show_deleted = true;

        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| style.animation_time = 0.0);
        frame(&ctx, mv, vec![]);
        let output = frame(&ctx, mv, vec![]);
        let docs = entry_position(&output, "Docs", false);
        let arrow = output
            .shapes
            .iter()
            .find_map(|shape| {
                let egui::Shape::Path(path) = &shape.shape else {
                    return None;
                };
                let rect = path.visual_bounding_rect();
                (path.points.len() == 3 && rect.right() < docs.x && rect.y_range().contains(docs.y))
                    .then(|| rect.center())
            })
            .expect("Docs expand arrow");
        for pos in [arrow, docs] {
            frame(&ctx, mv, vec![Event::PointerMoved(pos), button(pos, true)]);
            frame(&ctx, mv, vec![button(pos, false)]);
        }
        assert_eq!(mv.current_dir_clus, folder);
        let output = frame(&ctx, mv, vec![]);
        let note = entry_position(&output, "Note", true);
        assert!(
            entry_position(&output, "Note", false).x < note.x,
            "expected Note in both panels"
        );
        frame(
            &ctx,
            mv,
            vec![Event::PointerMoved(note), button(note, true)],
        );
        frame(&ctx, mv, vec![button(note, false)]);

        crate::panels::tree::take_read_clusters();
        let output = frame(&ctx, mv, vec![Event::PointerGone]);
        let selection_color = ctx.global_style().visuals.selection.bg_fill;
        for (name, selected) in [
            ("Note", true),
            ("Sibling", false),
            ("Note [deleted]", false),
            ("RootNote", false),
        ] {
            let tree_label = entry_position(&output, name, false);
            assert!(tree_label.x < note.x, "missing tree label for {name}");
            let highlighted = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect)
                    if rect.fill == selection_color && rect.rect.contains(tree_label))
            });
            assert_eq!(highlighted, selected, "tree highlight for {name}");
        }
        assert_eq!(crate::panels::tree::take_read_clusters(), [root, folder]);
    });
}
