//! Application screens, menus and event handling.
//!
//! `PaladinApp` renders the active screen, dispatches commands from menus,
//! shortcuts and panels, then applies any requested screen transition.

pub(crate) mod allocation_map;
pub(crate) mod compare;
pub(crate) mod create_iso;
pub(crate) mod edit_copy;
pub(crate) mod find;
mod picker;
pub(crate) mod qemu;
pub(crate) mod splash;
pub(crate) mod status;
pub(crate) mod transfer;
pub(crate) mod verify;

#[cfg(test)]
mod clipboard_tests;
#[cfg(test)]
mod conversion_tests;
#[cfg(test)]
mod deleted_tests;
#[cfg(test)]
mod dialog_tests;
#[cfg(test)]
mod drag_tests;
#[cfg(test)]
mod drag_ui_tests;
#[cfg(test)]
mod find_tests;
#[cfg(test)]
mod import_tests;
#[cfg(test)]
mod mount_tests;
#[cfg(test)]
mod preview_document_tests;
#[cfg(test)]
mod preview_range_tests;
#[cfg(test)]
mod preview_save_tests;
#[cfg(test)]
mod readonly_tests;
#[cfg(test)]
mod splash_tests;

use eframe::egui;
use paladin_core::{FileConversion, RedSeaImage};

use crate::state::{AppState, BreadcrumbEntry, MountForm, MountedVolume};

#[cfg(test)]
fn test_frame(
    ctx: &egui::Context,
    input: egui::RawInput,
    render: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(input, render);
    // Headless tests inspect shapes and commands without a renderer to upload textures.
    output.textures_delta.clear();
    output
}

const VERSION_LABEL: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// The top-level eframe application.
pub struct PaladinApp {
    /// The [`eframe::App::ui`] loop applies state transitions.
    pub state: AppState,
}

impl PaladinApp {
    /// Construct the app and load egui-phosphor icons into the font atlas.
    /// Called once by eframe at window creation.
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Install icons before the first frame.
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        cc.egui_ctx.set_fonts(fonts);

        // Allow filename selection. The listing handles Alt+drag separately from moves.
        cc.egui_ctx.global_style_mut(|style| {
            style.interaction.selectable_labels = true;
        });

        Self {
            state: AppState::Splash(splash::Splash::new(&cc.egui_ctx)),
        }
    }
}

impl eframe::App for PaladinApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let dialog_was_open = matches!(&self.state, AppState::Mounted(mv) if mv.pending.is_some());
        // Check shortcuts before rendering so edits in a dialog cannot trigger file operations.
        let shortcut_action = keyboard_shortcut_action(ui.ctx(), &self.state);

        // Defer menu commands until the menu releases its borrow of the current screen.
        let menu_action = if matches!(self.state, AppState::Splash(_)) {
            None
        } else {
            render_menu_bar(ui, &self.state)
        };

        // Render the active screen and collect its requested transition.
        let transition = match &mut self.state {
            AppState::Splash(splash) => splash.show(ui).then_some(Transition::Welcome),
            AppState::NoVolume => render_welcome(ui),
            AppState::MountDialog(form) => render_mount_dialog(ui.ctx(), form),
            AppState::CreateIso(form) => form.show(ui.ctx()),
            AppState::Mounted(mv) => render_mounted(ui, mv),
        };

        // Dispatch menu commands before shortcuts and panel actions.
        if let Some(action) = menu_action {
            apply_menu_action(&mut self.state, action);
        }
        if let Some(action) = shortcut_action {
            apply_menu_action(&mut self.state, action);
        }

        // Process host drops only when the mount was free of dialogs throughout the frame.
        if let AppState::Mounted(mv) = &mut self.state
            && !dialog_was_open
            && mv.pending.is_none()
        {
            process_dropped_files(ui.ctx(), mv);
        }

        // Take context-menu commands after processing host imports.
        let panel_action = if let AppState::Mounted(mv) = &mut self.state {
            mv.pending_panel_action.take()
        } else {
            None
        };
        if let Some(action) = panel_action {
            apply_menu_action(&mut self.state, action);
        }

        if let AppState::Mounted(mv) = &mut self.state {
            apply_pending_drop(mv);
        }

        // Then apply panel-requested transition, if any.
        if let Some(t) = transition {
            apply_transition(&mut self.state, t);
        }
    }
}

// ======================================================================
// Menu bar
// ======================================================================

/// Commands shared by the menu bar, keyboard shortcuts and context menus.
#[derive(Clone, Copy)]
pub enum MenuAction {
    OpenDialog,
    EditCopy,
    BootQemu,
    CreateIso,
    CloseVolume,
    FindInVolume,
    ToggleShowDeleted,
    VerifyVolume,
    AllocationMap,
    NewFile,
    NewFolder,
    ImportFiles,
    ImportFolder,
    ExportFolder,
    ExportCurrentFolder,
    CompareFolder,
    CompareRoot,
    PreviewFile,
    Rename,
    Delete,
    Compress,
    Decompress,
    /// Copy the selected entry on the next successful paste.
    Copy,
    /// Move the selected entry on the next successful paste.
    Cut,
    /// Paste into the current directory or the destination chosen in the tree.
    Paste,
    Quit,
}

/// Find is available on any mounted volume without an active modal.
/// Editing shortcuts also require a writable mount and no focused text field.
fn keyboard_shortcut_action(ctx: &egui::Context, state: &AppState) -> Option<MenuAction> {
    let AppState::Mounted(mv) = state else {
        return None;
    };
    if mv.pending.is_some() {
        return None;
    }
    if ctx.input_mut(|i| {
        !i.modifiers.shift
            && !i.modifiers.alt
            && (i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                || i.consume_key(egui::Modifiers::CTRL, egui::Key::F))
    }) {
        return Some(MenuAction::FindInVolume);
    }
    // Delete in a preview range field edits the number.
    if mv.read_only
        || ctx
            .memory(|m| m.focused())
            .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some())
    {
        return None;
    }
    let has_selection = mv.selected_entry.is_some();

    ctx.input(|i| {
        if i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::N) {
            return Some(MenuAction::NewFolder);
        }
        if i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::N) {
            return Some(MenuAction::NewFile);
        }
        if has_selection && i.key_pressed(egui::Key::F2) {
            return Some(MenuAction::Rename);
        }
        if has_selection && i.key_pressed(egui::Key::Delete) {
            return Some(MenuAction::Delete);
        }
        None
    })
}

/// Render the top menu bar. Returns a `MenuAction` if the user clicked
/// something actionable; `None` otherwise.
fn render_menu_bar(ui: &mut egui::Ui, state: &AppState) -> Option<MenuAction> {
    let mut action = None;
    let is_mounted = matches!(state, AppState::Mounted(_));
    let writable = matches!(state, AppState::Mounted(mv) if !mv.read_only);
    let can_open_image_dialog = is_mounted || matches!(state, AppState::NoVolume);
    let has_selection = matches!(
        state,
        AppState::Mounted(mv) if mv.selected_entry.is_some() && mv.pending.is_none()
    );
    let can_paste = writable
        && matches!(state, AppState::Mounted(mv) if mv.clipboard.is_some() && mv.pending.is_none());
    egui::Panel::top("menu_bar").show(ui, |ui| {
        if matches!(state, AppState::CreateIso(_)) || matches!(state, AppState::Mounted(mv) if mv.pending.is_some()) {
            ui.disable();
        }
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.add_enabled(can_open_image_dialog, egui::Button::new("Create ISO…")).clicked() {
                    action = Some(MenuAction::CreateIso);
                    ui.close();
                }
                if ui.add_enabled(can_open_image_dialog, egui::Button::new("Open ISO...")).clicked() {
                    action = Some(MenuAction::OpenDialog);
                    ui.close();
                }
                if ui.add_enabled(matches!(state, AppState::Mounted(mv) if mv.read_only),
                    egui::Button::new("Edit a copy…")).clicked() {
                    action = Some(MenuAction::EditCopy);
                    ui.close();
                }
                if ui.add_enabled(matches!(state, AppState::Mounted(mv) if mv.volume_byte_offset == paladin_core::iso::VOLUME_BYTE_OFFSET),
                    egui::Button::new("Boot in QEMU…")).clicked() {
                    action = Some(MenuAction::BootQemu);
                    ui.close();
                }
                if ui.add_enabled(is_mounted, egui::Button::new("Close Volume"))
                    .clicked()
                {
                    action = Some(MenuAction::CloseVolume);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(writable, egui::Button::new("New File..."))
                    .clicked()
                {
                    action = Some(MenuAction::NewFile);
                    ui.close();
                }
                if ui.add_enabled(writable, egui::Button::new("New Folder..."))
                    .clicked()
                {
                    action = Some(MenuAction::NewFolder);
                    ui.close();
                }
                ui.separator();
                if ui.add_enabled(writable, egui::Button::new("Import files…")).clicked() {
                    action = Some(MenuAction::ImportFiles);
                    ui.close();
                }
                if ui.add_enabled(writable, egui::Button::new("Import folder…")).clicked() {
                    action = Some(MenuAction::ImportFolder);
                    ui.close();
                }
                if ui.add_enabled(is_mounted, egui::Button::new("Export current folder…")).clicked() {
                    action = Some(MenuAction::ExportCurrentFolder);
                    ui.close();
                }
                if ui.button("Quit").clicked() {
                    action = Some(MenuAction::Quit);
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                let shortcut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::F);
                let find = egui::Button::new("Find in Volume…").shortcut_text(ui.ctx().format_shortcut(&shortcut));
                if ui.add_enabled(is_mounted, find).clicked() {
                    action = Some(MenuAction::FindInVolume);
                    ui.close();
                }
                ui.separator();
                for (label, enabled, request) in [
                    ("Cut", writable && has_selection, MenuAction::Cut),
                    ("Copy", writable && has_selection, MenuAction::Copy),
                    ("Paste", can_paste, MenuAction::Paste),
                ] {
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                        action = Some(request);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.add_enabled(writable && has_selection, egui::Button::new("Rename..."))
                    .clicked()
                {
                    action = Some(MenuAction::Rename);
                    ui.close();
                }
                if ui.add_enabled(writable && has_selection, egui::Button::new("Delete"))
                    .clicked()
                {
                    action = Some(MenuAction::Delete);
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                if ui.add_enabled(is_mounted, egui::Button::new("Allocation map…")).clicked() {
                    action = Some(MenuAction::AllocationMap);
                    ui.close();
                }
                if ui.add_enabled(is_mounted, egui::Button::new("Verify volume…")).clicked() {
                    action = Some(MenuAction::VerifyVolume);
                    ui.close();
                }
                let mut show_deleted = matches!(state, AppState::Mounted(mv) if mv.show_deleted);
                let can_toggle = matches!(state, AppState::Mounted(mv) if mv.pending.is_none());
                if ui.add_enabled(can_toggle, egui::Checkbox::new(&mut show_deleted, "Show deleted")).changed() {
                    action = Some(MenuAction::ToggleShowDeleted);
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                ui.label("Paladin — RedSea filesystem browser");
                ui.label(VERSION_LABEL);
            });
        });
    });
    action
}

/// Apply a menu action to the current state.
fn apply_menu_action(state: &mut AppState, action: MenuAction) {
    if matches!(state, AppState::CreateIso(_))
        || matches!(state, AppState::Mounted(mv) if mv.pending.is_some())
    {
        return;
    }
    if matches!(state, AppState::Mounted(mv) if mv.read_only)
        && matches!(
            action,
            MenuAction::NewFile
                | MenuAction::NewFolder
                | MenuAction::ImportFiles
                | MenuAction::ImportFolder
                | MenuAction::Rename
                | MenuAction::Delete
                | MenuAction::Compress
                | MenuAction::Decompress
                | MenuAction::Cut
                | MenuAction::Copy
                | MenuAction::Paste
        )
    {
        return;
    }
    match action {
        MenuAction::EditCopy => {
            if let AppState::Mounted(mv) = state
                && mv.read_only
                && let Err(message) = edit_copy::edit_a_copy(mv, |name| {
                    rfd::FileDialog::new()
                        .set_title("Save a new editable image")
                        .set_file_name(name.to_string_lossy())
                        .save_file()
                })
            {
                mv.pending = Some(crate::state::PendingAction::ConversionError {
                    title: "Edit a copy failed",
                    message,
                });
            }
        }
        MenuAction::BootQemu => {
            if let AppState::Mounted(mv) = state {
                qemu::start(mv);
            }
        }
        MenuAction::CreateIso | MenuAction::OpenDialog => {
            if matches!(state, AppState::NoVolume | AppState::Mounted(_)) {
                let previous = match std::mem::take(state) {
                    AppState::Mounted(volume) => Some(volume),
                    _ => None,
                };
                *state = if matches!(action, MenuAction::OpenDialog) {
                    AppState::MountDialog(MountForm {
                        previous,
                        ..MountForm::default()
                    })
                } else {
                    AppState::CreateIso(Box::new(create_iso::IsoForm::new(previous)))
                };
            }
        }
        MenuAction::CloseVolume => {
            *state = AppState::NoVolume;
        }
        MenuAction::FindInVolume => {
            if let AppState::Mounted(mv) = state {
                mv.pending = Some(crate::state::PendingAction::Find(Box::default()));
            }
        }
        MenuAction::ToggleShowDeleted => {
            if let AppState::Mounted(mv) = state
                && mv.pending.is_none()
            {
                mv.show_deleted = !mv.show_deleted;
                if !mv.show_deleted {
                    mv.deleted_selection = None;
                }
            }
        }
        MenuAction::VerifyVolume => {
            if let AppState::Mounted(mv) = state {
                mv.pending = Some(crate::state::PendingAction::Verify(None));
            }
        }
        MenuAction::AllocationMap => {
            if let AppState::Mounted(mv) = state {
                mv.pending = Some(crate::state::PendingAction::AllocationMap(None));
            }
        }
        MenuAction::Quit => {
            std::process::exit(0);
        }
        MenuAction::NewFile => {
            if let AppState::Mounted(mv) = state {
                mv.pending = Some(crate::state::PendingAction::NewFile {
                    host_path: None,
                    name: String::new(),
                    host_size: None,
                    compress: false,
                    error: None,
                });
            }
        }
        MenuAction::NewFolder => {
            if let AppState::Mounted(mv) = state {
                mv.pending = Some(crate::state::PendingAction::NewFolder {
                    name: String::new(),
                    error: None,
                });
            }
        }
        MenuAction::ImportFiles => {
            if let AppState::Mounted(mv) = state
                && let Some(paths) = rfd::FileDialog::new()
                    .set_title("Import files into this directory")
                    .pick_files()
            {
                import_host_paths(mv, mv.current_dir_clus, &paths);
            }
        }
        MenuAction::ImportFolder => {
            if let AppState::Mounted(mv) = state {
                transfer::choose_import(mv);
            }
        }
        MenuAction::ExportFolder | MenuAction::ExportCurrentFolder => {
            if let AppState::Mounted(mv) = state {
                transfer::choose_export(mv, matches!(action, MenuAction::ExportFolder));
            }
        }
        MenuAction::CompareFolder | MenuAction::CompareRoot => {
            if let AppState::Mounted(mv) = state
                && mv.pending.is_none()
            {
                compare::choose_folder(mv, matches!(action, MenuAction::CompareRoot));
            }
        }
        MenuAction::PreviewFile => {
            if let AppState::Mounted(mv) = state
                && let Some(target) = mv.selected_target().filter(|t| !t.entry.attr.is_dir())
            {
                crate::panels::preview::load(mv, &target.entry);
            }
        }
        MenuAction::Rename => {
            if let AppState::Mounted(mv) = state
                && let Some(target) = mv.selected_target()
            {
                let new_name = crate::dialogs::rename::editable_name(&target.entry.name);
                mv.pending = Some(crate::state::PendingAction::Rename {
                    target,
                    new_name,
                    error: None,
                });
            }
        }
        MenuAction::Delete => {
            if let AppState::Mounted(mv) = state
                && let Some(target) = mv.selected_target()
            {
                let count = if target.entry.attr.is_dir() {
                    mv.img.count_live_children(target.entry.clus)
                } else {
                    Ok(0)
                };
                let (live_child_count, error) = match count {
                    Ok(n) => (Some(n), None),
                    Err(e) => (None, Some(e.to_string())),
                };
                mv.pending = Some(crate::state::PendingAction::DeleteConfirm {
                    target,
                    live_child_count,
                    error,
                });
            }
        }
        MenuAction::Compress | MenuAction::Decompress => {
            if let AppState::Mounted(mv) = state {
                let conversion = if matches!(action, MenuAction::Compress) {
                    FileConversion::Compress
                } else {
                    FileConversion::Decompress
                };
                crate::dialogs::convert::open(mv, conversion);
            }
        }
        MenuAction::Copy => {
            apply_clipboard_capture(state, crate::state::ClipboardMode::Copy);
        }
        MenuAction::Cut => {
            apply_clipboard_capture(state, crate::state::ClipboardMode::Cut);
        }
        MenuAction::Paste => {
            apply_paste(state);
        }
    }
}

/// Capture the selected record only if the current directory still contains it.
fn apply_clipboard_capture(state: &mut AppState, mode: crate::state::ClipboardMode) {
    let AppState::Mounted(mv) = state else {
        return;
    };
    if mv.pending.is_some() {
        return;
    }
    let Some(target) = mv.selected_target() else {
        return;
    };
    mv.clipboard = Some(crate::state::Clipboard {
        source_display: target.entry.name_str().into_owned(),
        is_dir: target.entry.attr.is_dir(),
        source: crate::state::EntrySource {
            parent: target.parent,
            index: target.index,
            name: target.entry.name,
        },
        mode,
    });
}

/// Paste into the directory chosen by the tree's “Paste here” action or,
/// for an ordinary paste, into the current directory.
///
/// Cut calls `move_entry`. A same-folder cut reports an error.
/// File copy uses `copy_file_in` to preserve stored bytes, attributes and
/// the timestamp. Folder copy uses `copy_dir_in` on the current live subtree.
///
/// A successful paste clears the clipboard and refreshes the destination.
/// A failed paste displays the error and keeps the clipboard available for retry.
fn apply_paste(state: &mut AppState) {
    let AppState::Mounted(mv) = state else {
        return;
    };
    if mv.pending.is_some() {
        return;
    }

    // Capture the clipboard and destination before modifying the mount.
    let clip = match mv.clipboard.clone() {
        Some(c) => c,
        None => return,
    };
    let dst_parent_clus = mv.paste_target_override.unwrap_or(mv.current_dir_clus);
    mv.paste_target_override = None;

    // Same-parent cut is rejected explicitly (would be a no-op).
    if matches!(clip.mode, crate::state::ClipboardMode::Cut)
        && clip.source.parent == dst_parent_clus
    {
        let display = clip.source_display.clone();
        report_paste_result(
            mv,
            display,
            Err("cannot cut + paste into the same folder".to_string()),
        );
        return;
    }

    let result = clip
        .source
        .validate(&mut mv.img)
        .and_then(|()| match clip.mode {
            crate::state::ClipboardMode::Cut => move_entry(mv, &clip.source, dst_parent_clus),
            crate::state::ClipboardMode::Copy if clip.is_dir => mv
                .img
                .copy_dir_in(
                    clip.source.parent,
                    &clip.source.name,
                    dst_parent_clus,
                    &clip.source.name,
                )
                .map(|new_dst| refresh_destination(mv, dst_parent_clus, new_dst))
                .map_err(|e| e.to_string()),
            crate::state::ClipboardMode::Copy => mv
                .img
                .copy_file_in(
                    clip.source.parent,
                    &clip.source.name,
                    dst_parent_clus,
                    &clip.source.name,
                )
                .map(|new_dst| refresh_destination(mv, dst_parent_clus, new_dst))
                .map_err(|e| e.to_string()),
        });

    let display = clip.source_display.clone();
    let was_ok = result.is_ok();
    report_paste_result(mv, display, result);
    // A successful paste consumes both Cut and Copy requests.
    if was_ok {
        mv.clipboard = None;
        // The original selection may no longer refer to a live slot.
        mv.clear_selection();
    }
}

/// Defer disk writes until all panels have released their snapshot of the directory.
pub fn dispatch_drop(mv: &mut MountedVolume, source: crate::state::EntrySource, dst: i64) {
    if !mv.read_only
        && mv.pending.is_none()
        && source.parent != dst
        && !matches!(source.name.as_slice(), b"." | b"..")
    {
        mv.pending_drop = Some((source, dst));
    }
}

fn apply_pending_drop(mv: &mut MountedVolume) {
    let Some((source, dst)) = mv.pending_drop.take() else {
        return;
    };
    if mv.read_only || mv.pending.is_some() {
        return;
    }
    if let Err(error) = source
        .validate(&mut mv.img)
        .and_then(|()| move_entry(mv, &source, dst))
    {
        let display = String::from_utf8_lossy(&source.name).into_owned();
        report_paste_result(mv, display, Err(error));
    }
}

/// Use the drop results dialog for a failed paste or move.
fn report_paste_result(
    mv: &mut crate::state::MountedVolume,
    display: String,
    result: Result<(), String>,
) {
    if result.is_ok() {
        return;
    }
    mv.pending = Some(crate::state::PendingAction::DropResult {
        results: vec![(display, result)],
    });
}

/// Dragging and Cut/Paste both relocate the entry. Directory handles
/// must follow the destination if it had to move on disk to grow.
fn move_entry(
    mv: &mut MountedVolume,
    source: &crate::state::EntrySource,
    dst: i64,
) -> Result<(), String> {
    let src = source.parent;
    let name = source.name.as_slice();
    let new_dst = mv
        .img
        .move_between_dirs(src, name, dst, name)
        .map_err(|e| e.to_string())?;
    if let Some(clip) = &mut mv.clipboard
        && clip.source == *source
    {
        // The destination appends a new record. Follow its slot as well as
        // its parent so a subsequent paste still addresses the dragged entry.
        if let Ok((index, _)) = crate::state::unique_live_record(&mut mv.img, new_dst, name) {
            clip.source.parent = new_dst;
            clip.source.index = index;
        } else {
            mv.clipboard = None;
        }
    }
    refresh_destination(mv, dst, new_dst);
    // When the user drags an ancestor of the open directory, its contents
    // still live at the same cluster, but its old breadcrumb path is invalid.
    if mv
        .breadcrumbs
        .windows(2)
        .any(|pair| pair[0].clus == src && pair[1].name == name)
    {
        mv.breadcrumbs.truncate(1);
        if let Ok(path) = mv.img.live_directory_path(mv.current_dir_clus) {
            mv.breadcrumbs
                .extend(path.into_iter().map(|entry| BreadcrumbEntry {
                    name: entry.name,
                    clus: entry.clus,
                }));
        } else {
            mv.current_dir_clus = mv.img.boot().root_clus;
        }
    }
    mv.clear_selection();
    Ok(())
}

/// Commit the import and update the directory handles before another GUI
/// action or another item in the batch can use the old parent.
pub(crate) fn import_host_file(
    mv: &mut MountedVolume,
    parent: i64,
    name: &[u8],
    path: &std::path::Path,
    compress: bool,
) -> paladin_core::Result<i64> {
    let new_parent = mv.img.import_host_file_in(parent, name, path, compress)?;
    refresh_destination(mv, parent, new_parent);
    Ok(new_parent)
}

pub(crate) fn refresh_destination(mv: &mut MountedVolume, old: i64, new: i64) {
    if old == new {
        return;
    }
    let remap = |cluster: &mut i64| {
        if *cluster == old {
            *cluster = new;
        }
    };
    remap(&mut mv.current_dir_clus);
    for crumb in &mut mv.breadcrumbs {
        remap(&mut crumb.clus);
    }
    if let Some(clip) = &mut mv.clipboard {
        remap(&mut clip.source.parent);
    }
    if let Some(selection) = &mut mv.selected_entry {
        remap(&mut selection.parent);
    }
    if let Some(selection) = &mut mv.deleted_selection {
        remap(&mut selection.parent);
    }
    if let Some(target) = &mut mv.paste_target_override {
        remap(target);
    }
    if let Some((source, target)) = &mut mv.pending_drop {
        remap(&mut source.parent);
        remap(target);
    }
}

// ======================================================================
// State transitions
// ======================================================================

/// State transitions that panels can request by returning from their
/// render function.
enum Transition {
    /// Show the unmounted workspace after startup.
    Welcome,
    CancelMount,
    /// Keep the prior session available until the selected volume opens.
    SubmitMount,
    CloseCreateIso,
    OpenCreatedIso(Box<MountedVolume>),
}

/// Apply a transition to the state machine.
fn apply_transition(state: &mut AppState, t: Transition) {
    match t {
        Transition::CloseCreateIso => {
            if let AppState::CreateIso(form) = state {
                *state = form
                    .previous
                    .take()
                    .map_or(AppState::NoVolume, AppState::Mounted);
            }
        }
        Transition::OpenCreatedIso(volume) => *state = AppState::Mounted(volume),
        Transition::Welcome => {
            *state = AppState::NoVolume;
        }
        Transition::CancelMount => {
            if let AppState::MountDialog(form) = state {
                *state = form
                    .previous
                    .take()
                    .map_or(AppState::NoVolume, AppState::Mounted);
            }
        }
        Transition::SubmitMount => {
            if let AppState::MountDialog(form) = state {
                match try_mount(form) {
                    Ok(mv) => *state = AppState::Mounted(Box::new(mv)),
                    Err(msg) => form.error = Some(msg),
                }
            }
        }
    }
}

/// Try to mount a volume given the form values. Returns a [`MountedVolume`]
/// on success, or a human-readable error string on failure. Every error
/// path here produces a message the dialog can display inline.
fn try_mount(form: &mut MountForm) -> Result<MountedVolume, String> {
    let path = form
        .path
        .clone()
        .ok_or_else(|| "no file selected".to_string())?;

    let byte_offset = form.selected_offset()?;
    let candidate = form.detection.selected_candidate(&form.choice)?;
    let validate = |img: &mut RedSeaImage<std::fs::File>| match candidate {
        Some((file, volume)) => volume.validate_mount(file, img),
        None => Ok(()),
    };
    // An editable mount of this file already owns the exclusive writer lock.
    // Changing access modes must open a handle with the newly requested rights.
    if !form.read_only
        && let Some(previous) = &mut form.previous
        && !previous.read_only
        && previous
            .img
            .remount_checked_if_same_file(&path, byte_offset, validate)
            .map_err(|e| format!("mount failed: {e}"))?
    {
        let previous = form.previous.take().expect("same image is still mounted");
        return Ok(mounted_volume(path, byte_offset, previous.img, false));
    }
    let mut volume = mount_image_with_mode(path, byte_offset, form.read_only)?;
    validate(&mut volume.img).map_err(|e| format!("mount failed: {e}"))?;
    Ok(volume)
}

fn mount_image(path: std::path::PathBuf, byte_offset: u64) -> Result<MountedVolume, String> {
    mount_image_with_mode(path, byte_offset, false)
}

fn mount_image_with_mode(
    path: std::path::PathBuf,
    byte_offset: u64,
    read_only: bool,
) -> Result<MountedVolume, String> {
    let file = if read_only {
        std::fs::File::open(&path).map_err(|e| format!("cannot open image for reading: {e}"))?
    } else {
        paladin_core::open_image_for_edit(&path)
            .map_err(|e| format!("cannot open image for editing: {e}"))?
    };
    let img = RedSeaImage::mount(file, byte_offset).map_err(|e| format!("mount failed: {e}"))?;
    Ok(mounted_volume(path, byte_offset, img, read_only))
}

fn mounted_volume(
    path: std::path::PathBuf,
    byte_offset: u64,
    img: RedSeaImage<std::fs::File>,
    read_only: bool,
) -> MountedVolume {
    let root_clus = img.boot().root_clus;
    MountedVolume {
        img,
        read_only,
        status: None,
        path,
        volume_byte_offset: byte_offset,
        current_dir_clus: root_clus,
        breadcrumbs: vec![BreadcrumbEntry {
            name: b"/".to_vec(),
            clus: root_clus,
        }],
        selected_entry: None,
        reveal_listing_row: None,
        show_deleted: false,
        deleted_selection: None,
        preview: None,
        preview_error: None,
        pending: None,
        pending_panel_action: None,
        paste_target_override: None,
        clipboard: None,
        pending_drop: None,
    }
}

// ======================================================================
// Panel rendering
// ======================================================================

/// Render the welcome panel shown when no volume is mounted.
fn render_welcome(ui: &mut egui::Ui) -> Option<Transition> {
    egui::CentralPanel::default().show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.heading("Paladin");
            ui.add_space(8.0);
            ui.label("RedSea filesystem browser");
            ui.add_space(24.0);
            ui.label(
                egui::RichText::new(format!(
                    "{}  Use the File menu to open an image or create an ISO.",
                    egui_phosphor::regular::HARD_DRIVES,
                ))
                .weak(),
            );
        });
    });
    None
}

/// Render the mount dialog. Returns a Transition if the user clicked
/// Open or Cancel; None otherwise (field edits mutate `form` in place).
fn render_mount_dialog(ctx: &egui::Context, form: &mut MountForm) -> Option<Transition> {
    if form.poll_detection() {
        return Some(Transition::SubmitMount);
    }
    let mut transition = None;
    egui::Window::new("Open RedSea Volume")
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_min_width(480.0);

            ui.label("Image file");
            ui.horizontal(|ui| {
                let display = form.path.as_ref().map_or_else(
                    || "(none selected)".to_string(),
                    |p| p.display().to_string(),
                );
                ui.add(
                    egui::Label::new(egui::RichText::new(display).monospace().weak()).truncate(),
                );
            });
            ui.horizontal(|ui| {
                if ui.button("Browse...").clicked() {
                    let picked = picker::open("ISO / image", &["iso", "img", "bin"]).pick_file();
                    if let Some(path) = picked {
                        form.select_image(path, ctx);
                    }
                }
                if let Some(path) = &form.path
                    && ui.button("Rescan").clicked()
                {
                    form.select_image(path.clone(), ctx);
                }
            });

            ui.add_space(8.0);
            if form.path.is_some() {
                form.show_volume_options(ui);
            }
            if ui.checkbox(&mut form.read_only, "Open read-only").changed() {
                form.error = None;
            }

            if let Some(err) = &form.error {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(220, 80, 80), err);
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(form.can_open(), egui::Button::new("Open"))
                    .clicked()
                    && !form.defer_manual_open()
                {
                    transition = Some(Transition::SubmitMount);
                }
                if ui.button("Cancel").clicked() {
                    transition = Some(Transition::CancelMount);
                }
            });
        });
    transition
}

/// Render the mounted volume, then draw the active dialog above its panels.
fn render_mounted(ui: &mut egui::Ui, mv: &mut MountedVolume) -> Option<Transition> {
    // egui establishes modal layers between frames. Disable underlying inputs
    // immediately, including on the first frame after a dialog opens.
    let dialog_open = mv.pending.is_some();
    // Each pane owns its footer, so the two resize handles continue straight
    // through the status bar even while the user is dragging a divider.
    let status_height = status::height(ui);
    verify::update_status(ui.ctx(), mv);

    // Limit both dividers so a saved panel width cannot squeeze the name
    // column out of view when the window is narrower than before.
    const LISTING_MIN: f32 = 360.0;
    const PREVIEW_MIN: f32 = 260.0;
    let tree_max = (ui.available_width() - LISTING_MIN - PREVIEW_MIN).clamp(160.0, 400.0);
    egui::Panel::left("tree_panel")
        .frame(egui::Frame::NONE)
        .resizable(true)
        .default_size(220.0)
        .size_range(160.0..=tree_max)
        .show(ui, |ui| {
            if dialog_open {
                ui.disable();
            }
            status::image(ui, mv, status_height);
            egui::CentralPanel::default()
                .frame(egui::Frame::side_top_panel(ui.style()))
                .show(ui, |ui| {
                    egui::ScrollArea::both().show(ui, |ui| {
                        crate::panels::tree::show(ui, mv);
                    });
                });
        });

    // Reserve the preview pane before laying out the breadcrumb bar.
    let preview_max = (ui.available_width() - LISTING_MIN).clamp(PREVIEW_MIN, 700.0);
    egui::Panel::right("preview_panel")
        .frame(egui::Frame::NONE)
        .resizable(true)
        .default_size(360.0)
        .size_range(PREVIEW_MIN..=preview_max)
        .show(ui, |ui| {
            if dialog_open {
                ui.disable();
            }
            status::boot(ui, mv, status_height);
            egui::CentralPanel::default()
                .frame(egui::Frame::side_top_panel(ui.style()))
                .show(ui, |ui| crate::panels::preview::show(ui, mv));
        });

    status::volume(ui, mv, status_height);

    // Place breadcrumbs over the listing between the two side panels.
    egui::Panel::top("breadcrumbs_panel").show(ui, |ui| {
        if dialog_open {
            ui.disable();
        }
        ui.add_space(2.0);
        crate::panels::breadcrumbs::show(ui, mv);
        ui.add_space(2.0);
    });

    egui::CentralPanel::default().show(ui, |ui| {
        // Long names and narrow windows can push the Date column beyond the pane.
        if dialog_open {
            ui.disable();
        }
        egui::ScrollArea::horizontal()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                crate::panels::listing::show(ui, mv);
            });
    });

    let ctx = ui.ctx();
    // Render the active dialog after the browser panels.
    if mv.pending.is_some() {
        match mv.pending.as_ref().expect("just checked is_some") {
            crate::state::PendingAction::Compare(_) => compare::show(ctx, mv),
            crate::state::PendingAction::EditCopy(_) => edit_copy::show(ctx, mv),
            crate::state::PendingAction::Find(_) => find::show(ctx, mv),
            crate::state::PendingAction::Qemu(_) => qemu::show(ctx, mv),
            crate::state::PendingAction::Verify(_) => verify::show(ctx, mv),
            crate::state::PendingAction::AllocationMap(_) => allocation_map::show(ctx, mv),
            crate::state::PendingAction::NewFile { .. } => {
                crate::dialogs::new_file::show(ctx, mv);
            }
            crate::state::PendingAction::NewFolder { .. } => {
                crate::dialogs::new_folder::show(ctx, mv);
            }
            crate::state::PendingAction::Rename { .. } => {
                crate::dialogs::rename::show(ctx, mv);
            }
            crate::state::PendingAction::DeleteConfirm { .. } => {
                crate::dialogs::delete_confirm::show(ctx, mv);
            }
            crate::state::PendingAction::DropResult { .. } => {
                crate::dialogs::drop_result::show(ctx, mv);
            }
            crate::state::PendingAction::Convert { .. } => {
                crate::dialogs::convert::show(ctx, mv);
            }
            crate::state::PendingAction::SavePreview { .. } => {
                crate::dialogs::save_preview::show(ctx, mv, |name| {
                    rfd::FileDialog::new().set_file_name(name).save_file()
                });
            }
            crate::state::PendingAction::ConversionError { title, message } => {
                let mut close = false;
                egui::Modal::new(egui::Id::unique("conversion_error")).show(ctx, |ui| {
                    ui.set_max_width(460.0);
                    ui.heading(*title);
                    ui.label(message);
                    close = ui.button("Close").clicked();
                });
                if close {
                    mv.pending = None;
                }
            }
        }
    }

    // Show the import target only when the volume can accept a host drop.
    render_drop_overlay(ctx, mv);

    None
}

// ======================================================================
// Host file and folder imports
// ======================================================================

/// Import files or folders into the live folder under the pointer, or the
/// current directory when the drop lands on the background.
fn process_dropped_files(ctx: &egui::Context, mv: &mut crate::state::MountedVolume) {
    if mv.read_only {
        return;
    }
    let dropped = ctx.input(|i| i.raw.dropped_files.clone());
    if dropped.is_empty() {
        return;
    }

    let destination = transfer::hovered_target(ctx).map_or(mv.current_dir_clus, |t| t.0);
    import_host_paths(mv, destination, dropped.iter().map(|file| file.path()));
}

/// File picker and drop imports both follow a relocated destination. Each
/// item commits separately, so keep going and report any failures together.
pub(crate) fn import_host_paths(
    mv: &mut MountedVolume,
    mut destination: i64,
    paths: impl IntoIterator<Item = impl AsRef<std::path::Path>>,
) {
    let mut results = Vec::new();
    for path in paths {
        let path = path.as_ref();
        let result = import_host_path(mv, path, destination).map(|moved| destination = moved);
        let basename = path.file_name().unwrap_or(path.as_os_str());
        let display = compare::display_path(basename.as_encoded_bytes());
        results.push((display, result));
    }

    // The next listing refresh shows successful imports.
    if results.iter().any(|(_, r)| r.is_err()) {
        mv.pending = Some(crate::state::PendingAction::DropResult { results });
    }
}

/// Import one file or folder and return the updated destination cluster.
fn import_host_path(
    mv: &mut MountedVolume,
    path: &std::path::Path,
    destination: i64,
) -> Result<i64, String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("cannot stat: {e}"))?;
    if metadata.is_dir() {
        return transfer::import(mv, path, destination);
    }

    // Match recursive import. Unix basenames may contain arbitrary non-UTF-8
    // bytes, and names that look identical in lossy text can be distinct.
    let filename_os = path
        .file_name()
        .ok_or_else(|| "cannot derive filename from path".to_string())?;
    #[cfg(windows)]
    if filename_os.to_str().is_none() {
        return Err("host filename is not valid Unicode".into());
    }

    import_host_file(mv, destination, filename_os.as_encoded_bytes(), path, false)
        .map_err(|e| e.to_string())
}

/// Show the destination of the pending host import in a noninteractive overlay.
fn render_drop_overlay(ctx: &egui::Context, mv: &crate::state::MountedVolume) {
    let hovered_count = ctx.input(|i| i.raw.hovered_files.len());
    if hovered_count == 0 {
        return;
    }
    if mv.read_only || mv.pending.is_some() {
        return;
    }

    // The leading slash represents the root breadcrumb.
    let path_display = if mv.breadcrumbs.len() <= 1 {
        "/".to_string()
    } else {
        let parts: Vec<_> = mv
            .breadcrumbs
            .iter()
            .skip(1)
            .map(|b| compare::display_path(&b.name))
            .collect();
        format!("/{}", parts.join("/"))
    };

    let mut label = match hovered_count {
        1 => "Drop to import".to_owned(),
        n => format!("Drop to import {n} items"),
    };
    // Some native drags deliver a file list before the first position.
    // Don't promise the open directory when the actual target is unknown.
    if ctx.input(|i| i.pointer.hover_pos().is_some()) {
        let target = transfer::hovered_target(ctx).map_or(path_display, |t| t.1);
        label.push_str(" into ");
        label.push_str(&target);
    }

    egui::Area::new(egui::Id::unique("drop_overlay"))
        .interactable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_rgba_unmultiplied(20, 60, 100, 220))
                .stroke(egui::Stroke::new(
                    2.0_f32,
                    egui::Color32::from_rgb(80, 160, 240),
                ))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(24, 18))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&label)
                            .color(egui::Color32::WHITE)
                            .size(16.0),
                    );
                });
        });
}

#[cfg(test)]
mod tests {
    use crate::dialogs::mount::parse_byte_offset;

    #[test]
    fn parses_decimal() {
        assert_eq!(parse_byte_offset("0").unwrap(), 0);
        assert_eq!(parse_byte_offset("45056").unwrap(), 0xB000);
        assert_eq!(parse_byte_offset("  42  ").unwrap(), 42);
    }

    #[test]
    fn parses_hex_both_cases() {
        assert_eq!(parse_byte_offset("0xB000").unwrap(), 0xB000);
        assert_eq!(parse_byte_offset("0Xb000").unwrap(), 0xB000);
        assert_eq!(parse_byte_offset("0x0").unwrap(), 0);
    }

    #[test]
    fn rejects_empty_and_garbage() {
        assert!(parse_byte_offset("").is_err());
        assert!(parse_byte_offset("   ").is_err());
        assert!(parse_byte_offset("0xZZZ").is_err());
        assert!(parse_byte_offset("not a number").is_err());
    }

    #[test]
    fn rejects_overflow() {
        // u64::MAX in hex is 16 F's; 17 overflows.
        assert!(parse_byte_offset("0xFFFFFFFFFFFFFFFFF").is_err());
    }
}
