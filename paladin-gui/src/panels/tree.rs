//! Directory tree with lazy expansion.
//!
//! The tree reads the root and each expanded directory once per repaint. The
//! triangle toggles expansion independently of the folder label, which opens
//! the folder in the listing. Recursion carries the path from the root so a
//! click can replace the breadcrumb trail even when a stored `..` is stale.

use eframe::egui;
use paladin_core::DirEntry;

use super::{RowIndex, directory_rows};
use crate::app::{MenuAction, compare::display_path};
use crate::state::{BreadcrumbEntry, MountedVolume};

#[cfg(test)]
thread_local! {
    static READ_CLUSTERS: std::cell::RefCell<Vec<i64>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn take_read_clusters() -> Vec<i64> {
    READ_CLUSTERS.with(|reads| reads.take())
}

/// Keep tree reads here so the repaint test can count them separately from the listing panel.
fn read_directory(mv: &mut MountedVolume, cluster: i64) -> paladin_core::Result<Vec<DirEntry>> {
    #[cfg(test)]
    READ_CLUSTERS.with(|reads| reads.borrow_mut().push(cluster));
    mv.img.read_dir(cluster)
}

/// Render the root and its expanded descendants.
pub fn show(ui: &mut egui::Ui, mv: &mut MountedVolume) {
    let root_clus = mv.img.boot().root_clus;
    let root_path = vec![BreadcrumbEntry {
        name: b"/".to_vec(),
        clus: root_clus,
    }];

    // Apply navigation and menu actions after traversing the tree.
    let mut clicked_path: Option<Vec<BreadcrumbEntry>> = None;
    let mut context_pick: Option<TreeContextPick> = None;
    // The tree root accepts moved entries but cannot itself be moved.
    let root_label = format!("{}  /", egui_phosphor::regular::FOLDER_OPEN);
    let root_resp = ui.add(
        egui::Label::new(egui::RichText::new(root_label).strong()).sense(egui::Sense::click()),
    );

    if !mv.read_only {
        if let Some(payload) = super::dropped_entry(&root_resp) {
            crate::app::dispatch_drop(mv, payload, root_clus);
        }
        crate::app::transfer::host_target(&root_resp, root_clus, "/");
    }
    root_resp.context_menu(|ui| {
        if let Some(action) = super::compare_folder_item(ui, MenuAction::CompareRoot) {
            mv.pending_panel_action = Some(action);
        }
        if !mv.read_only {
            paste_here_item(
                ui,
                mv.clipboard.is_some(),
                root_clus,
                &root_path,
                &mut context_pick,
            );
        }
    });

    render_children(
        ui,
        mv,
        root_clus,
        &root_path,
        &mut clicked_path,
        &mut context_pick,
    );

    if let Some(path) = clicked_path {
        mv.current_dir_clus = path
            .last()
            .expect("clicked_path always has root as first entry")
            .clus;
        mv.breadcrumbs = path;
        mv.clear_selection();
    }

    // Apply the pick while the rendered entry indices are still current.
    // Disk writes are deferred until the mounted panels finish rendering.
    if let Some(pick) = context_pick {
        apply_tree_context_pick(mv, pick);
    }
}

/// A command from a tree row. Entry actions select the item in its parent
/// directory first. Paste uses the clicked directory as the destination.
enum TreeContextPick {
    EntryAction {
        /// Root-to-parent path of the chosen entry.
        parent_path: Vec<BreadcrumbEntry>,
        slot: usize,
        entry: DirEntry,
        /// Operation chosen for the target.
        action: MenuAction,
    },
    PasteIntoDir {
        /// Cluster used for the paste target override.
        dst_clus: i64,
        /// Breadcrumbs for the destination directory.
        dst_path: Vec<BreadcrumbEntry>,
    },
}

/// Select the command target and queue the action for the update loop.
fn apply_tree_context_pick(mv: &mut MountedVolume, pick: TreeContextPick) {
    if mv.pending.is_some() {
        return;
    }
    match pick {
        TreeContextPick::EntryAction {
            parent_path,
            slot,
            entry,
            action,
        } => {
            mv.current_dir_clus = parent_path.last().expect("parent path contains root").clus;
            mv.breadcrumbs = parent_path;
            mv.clear_selection();
            mv.select_live(slot, &entry);
            mv.pending_panel_action = Some(action);
        }
        TreeContextPick::PasteIntoDir { dst_clus, dst_path } => {
            mv.paste_target_override = Some(dst_clus);
            mv.pending_panel_action = Some(MenuAction::Paste);
            // Show the destination in the listing when pasting from the tree.
            mv.current_dir_clus = dst_clus;
            mv.breadcrumbs = dst_path;
            mv.clear_selection();
        }
    }
}

/// Render the children in directory-first order, omitting the structural `..`.
/// Files and visible deleted records are leaves. Each expanded child receives
/// its own breadcrumb trail.
fn render_children(
    ui: &mut egui::Ui,
    mv: &mut MountedVolume,
    parent_clus: i64,
    parent_path: &[BreadcrumbEntry],
    clicked_path: &mut Option<Vec<BreadcrumbEntry>>,
    context_pick: &mut Option<TreeContextPick>,
) {
    // The listing reports read errors when the user opens the affected directory.
    let entries = match read_directory(mv, parent_clus) {
        Ok(v) => v,
        Err(_) => return,
    };

    let rows = directory_rows(&entries, mv.show_deleted);
    let directories = rows.iter().filter(|(entry, _)| entry.attr.is_dir());
    let files = rows.iter().filter(|(entry, _)| !entry.attr.is_dir());

    ui.indent("tree_indent", |ui| {
        for &(entry, index) in directories.chain(files) {
            if entry.name == b".." {
                continue;
            }
            match index {
                RowIndex::Deleted(slot) => {
                    render_deleted_leaf(ui, mv, parent_clus, parent_path, slot, entry);
                }
                RowIndex::Live(index) if entry.attr.is_dir() => {
                    render_dir_node(
                        ui,
                        mv,
                        entry,
                        index,
                        parent_path,
                        clicked_path,
                        context_pick,
                    );
                }
                RowIndex::Live(index) => {
                    render_file_node(ui, mv, entry, index, parent_clus, parent_path, context_pick);
                }
            }
        }
    });
}

/// A deleted directory's former cluster may already belong to another entry.
/// Render only the metadata from its parent, just as for a deleted file.
fn render_deleted_leaf(
    ui: &mut egui::Ui,
    mv: &mut MountedVolume,
    parent: i64,
    parent_path: &[BreadcrumbEntry],
    slot: usize,
    entry: &DirEntry,
) {
    let icon = if entry.attr.is_dir() {
        egui_phosphor::regular::FOLDER
    } else {
        egui_phosphor::regular::FILE
    };
    let label =
        egui::RichText::new(format!("{icon}  {} [deleted]", display_path(&entry.name))).weak();
    ui.push_id(("tree_deleted", parent, slot), |ui| {
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let response = ui.selectable_label(mv.is_deleted_selected(parent, slot), label);
            if response.clicked() || response.secondary_clicked() {
                mv.current_dir_clus = parent;
                mv.breadcrumbs = parent_path.to_vec();
                mv.select_deleted(parent, slot, entry.clone());
            }
        });
    });
}

/// Use separate click targets for toggling expansion and opening the folder.
/// Only an expanded header renders its children.
fn render_dir_node(
    ui: &mut egui::Ui,
    mv: &mut MountedVolume,
    dir: &DirEntry,
    slot: usize,
    parent_path: &[BreadcrumbEntry],
    clicked_path: &mut Option<Vec<BreadcrumbEntry>>,
    context_pick: &mut Option<TreeContextPick>,
) {
    let clus = dir.clus;
    let entry_action = |action| TreeContextPick::EntryAction {
        parent_path: parent_path.to_vec(),
        slot,
        entry: dir.clone(),
        action,
    };

    // Header clicks and child rendering share the same root-to-folder path.
    let mut this_path = parent_path.to_vec();
    this_path.push(BreadcrumbEntry {
        name: dir.name.clone(),
        clus,
    });

    // Use the cluster so identically named folders under different parents
    // have independent expansion states.
    let id = ui.make_persistent_id(("tree_node", clus));

    let is_current = mv.current_dir_clus == clus;

    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
        .show_header(ui, |ui| {
            let label = display_path(&dir.name);
            let resp = ui
                .selectable_label(
                    is_current,
                    format!("{}  {label}", egui_phosphor::regular::FOLDER),
                )
                .interact(egui::Sense::click_and_drag());
            let parent = parent_path
                .last()
                .expect("parent_path always contains root")
                .clus;
            if !mv.read_only {
                crate::app::transfer::host_target(&resp, clus, &label);
                super::drag_entry(&resp, parent, slot, dir);
                if let Some(payload) = super::dropped_entry(&resp) {
                    crate::app::dispatch_drop(mv, payload, clus);
                }
            }
            if resp.clicked() {
                *clicked_path = Some(this_path.clone());
            }

            let clipboard_present = mv.clipboard.is_some();
            resp.context_menu(|ui| {
                if mv.read_only {
                    *context_pick = super::read_only_entry_menu(ui, Some(dir)).map(entry_action);
                    return;
                }
                if let Some(action) = super::folder_menu_items(ui, dir) {
                    *context_pick = Some(entry_action(action));
                }
                if ui.button("Rename folder...").clicked() {
                    *context_pick = Some(entry_action(MenuAction::Rename));
                    ui.close();
                }
                if ui.button("Delete folder").clicked() {
                    *context_pick = Some(entry_action(MenuAction::Delete));
                    ui.close();
                }
                ui.separator();
                if ui.button("Cut").clicked() {
                    *context_pick = Some(entry_action(MenuAction::Cut));
                    ui.close();
                }
                if ui.button("Copy").clicked() {
                    *context_pick = Some(entry_action(MenuAction::Copy));
                    ui.close();
                }
                paste_here_item(ui, clipboard_present, clus, &this_path, context_pick);
            });
        })
        .body(|ui| {
            render_children(ui, mv, clus, &this_path, clicked_path, context_pick);
        });
}

fn paste_here_item(
    ui: &mut egui::Ui,
    clipboard_present: bool,
    dst_clus: i64,
    dst_path: &[BreadcrumbEntry],
    context_pick: &mut Option<TreeContextPick>,
) {
    if ui
        .add_enabled(clipboard_present, egui::Button::new("Paste here"))
        .on_disabled_hover_text("clipboard is empty — Cut or Copy something first")
        .clicked()
    {
        *context_pick = Some(TreeContextPick::PasteIntoDir {
            dst_clus,
            dst_path: dst_path.to_vec(),
        });
        ui.close();
    }
}

/// Clicking a file opens its parent and selects the row in the listing.
/// The selection alone does not request a preview.
fn render_file_node(
    ui: &mut egui::Ui,
    mv: &mut MountedVolume,
    file: &DirEntry,
    slot: usize,
    parent_clus: i64,
    parent_path: &[BreadcrumbEntry],
    context_pick: &mut Option<TreeContextPick>,
) {
    let name = display_path(&file.name);
    let entry_action = |action| TreeContextPick::EntryAction {
        parent_path: parent_path.to_vec(),
        slot,
        entry: file.clone(),
        action,
    };
    let is_selected = mv.is_live_selected(parent_clus, slot, file);

    ui.horizontal(|ui| {
        // Reserve the space occupied by the expansion triangle on directory rows.
        ui.add_space(14.0);

        let resp = ui
            .selectable_label(
                is_selected,
                format!("{}  {name}", egui_phosphor::regular::FILE),
            )
            .interact(egui::Sense::click_and_drag());
        if !mv.read_only {
            super::drag_entry(&resp, parent_clus, slot, file);
        }
        if resp.clicked() {
            // Select the file without queueing a menu command.
            mv.current_dir_clus = parent_clus;
            mv.breadcrumbs = parent_path.to_vec();
            mv.clear_selection();
            mv.select_live(slot, file);
        }

        let clipboard_present = mv.clipboard.is_some();
        resp.context_menu(|ui| {
            if mv.read_only {
                *context_pick = super::read_only_entry_menu(ui, Some(file)).map(entry_action);
                return;
            }
            if ui.button("Rename file...").clicked() {
                *context_pick = Some(entry_action(MenuAction::Rename));
                ui.close();
            }
            if ui.button("Delete file").clicked() {
                *context_pick = Some(entry_action(MenuAction::Delete));
                ui.close();
            }
            if let Some(action) = super::conversion_menu_item(ui, file) {
                *context_pick = Some(entry_action(action));
            }
            ui.separator();
            if ui.button("Cut").clicked() {
                *context_pick = Some(entry_action(MenuAction::Cut));
                ui.close();
            }
            if ui.button("Copy").clicked() {
                *context_pick = Some(entry_action(MenuAction::Copy));
                ui.close();
            }
            // Only directories accept Paste in the tree.
            let paste_button = ui.add_enabled(false, egui::Button::new("Paste"));
            if clipboard_present {
                paste_button.on_disabled_hover_text(
                    "Paste targets a folder, not a file — \
                     right-click a folder in the tree to paste there",
                );
            } else {
                paste_button
                    .on_disabled_hover_text("clipboard is empty — Cut or Copy something first");
            }
        });
    });
}
