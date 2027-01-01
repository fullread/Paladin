use std::path::{Path, PathBuf};

use eframe::egui;
use paladin_core::transfer::{export_folder_at, import_folder_in};

use super::refresh_destination;
use crate::state::{MountedVolume, PendingAction, validate_folder_trail};

pub(super) fn import(mv: &mut MountedVolume, source: &Path, parent: i64) -> Result<i64, String> {
    let name = source.file_name().ok_or("choose a named host folder")?;
    let moved = import_folder_in(
        &mut mv.img,
        source,
        parent,
        name.as_encoded_bytes(),
        &[&mv.path],
    )
    .map_err(|e| e.to_string())?;
    refresh_destination(mv, parent, moved);
    Ok(moved)
}

pub(super) fn choose_import(mv: &mut MountedVolume) {
    if let Some(path) = rfd::FileDialog::new()
        .set_title("Import folder into this directory")
        .pick_folder()
        && let Err(message) = import(mv, &path, mv.current_dir_clus)
    {
        mv.pending = Some(PendingAction::ConversionError {
            title: "Import folder failed",
            message,
        });
    }
}

pub(super) fn choose_export(mv: &mut MountedVolume, selected: bool) {
    if let Err(message) = export(mv, selected, |default| {
        rfd::FileDialog::new()
            .set_title("Export to a new folder")
            .set_file_name(default)
            .save_file()
    }) {
        mv.pending = Some(PendingAction::ConversionError {
            title: "Export folder failed",
            message,
        });
    }
}

fn export(
    mv: &mut MountedVolume,
    selected: bool,
    choose: impl FnOnce(&str) -> Option<PathBuf>,
) -> Result<(), String> {
    let target = if selected {
        Some(
            mv.selected_target()
                .filter(|t| t.entry.is_live_child_dir())
                .ok_or("Select a live image folder to export.")?,
        )
    } else {
        None
    };
    // The native picker needs a text suggestion. Avoid silently substituting
    // replacement characters for bytes that cannot be represented in UTF-8.
    let name = match &target {
        Some(target) => Some(&target.entry.name),
        None => mv.breadcrumbs.last().map(|c| &c.name),
    };
    let default = name
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .filter(|&s| !matches!(s, "" | "." | "..") && !s.contains(['/', '\\', ':']))
        .unwrap_or("RedSea");
    let Some(path) = choose(default) else {
        return Ok(());
    };

    // Only take the shared read lock after the picker closes. Validate and
    // export on that same reader so the directory cannot move between them.
    let mut stable;
    let image = if mv.read_only {
        stable = mv.inspection_reader().map_err(|e| e.to_string())?;
        validate_folder_trail(&mut stable, mv.current_dir_clus, &mv.breadcrumbs)?;
        if let Some(target) = &target {
            target.validate(&mut stable, mv.current_dir_clus)?;
        }
        &mut stable
    } else {
        &mut mv.img
    };
    let cluster = target.map_or(mv.current_dir_clus, |target| target.entry.clus);
    export_folder_at(image, cluster, &path).map_err(|e| e.to_string())
}

const HOST_TARGET: &str = "paladin_host_drop_directory";

/// An external drop targets the live folder under the pointer. The target
/// expires after this UI pass, so dropping on empty space uses the open folder.
pub(crate) fn host_target(response: &egui::Response, cluster: i64, label: &str) {
    if response.ctx.input(|i| {
        (!i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty())
            && i.pointer
                .hover_pos()
                .is_some_and(|p| response.interact_rect.contains(p))
    }) {
        let pass = response.ctx.cumulative_pass_nr();
        response.ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique(HOST_TARGET),
                (pass, cluster, label.to_owned()),
            )
        });
    }
}

pub(crate) fn hovered_target(ctx: &egui::Context) -> Option<(i64, String)> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, i64, String)>(egui::Id::unique(HOST_TARGET)))
        .filter(|v| v.0 == pass)
        .map(|(_, cluster, label)| (cluster, label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{drag_tests::with_test_image, mount_image, mount_image_with_mode};
    use crate::state::BreadcrumbEntry;

    #[test]
    fn read_only_folder_export_rechecks_selected_and_current_folders_after_the_picker() {
        for selected in [true, false] {
            with_test_image(|path| {
                let mut writer = mount_image(path.to_owned(), 0).unwrap();
                let folder = writer.img.mkdir(b"Docs").unwrap();
                for name in [b"a", b"b", b"c", b"d", b"e"] {
                    writer.img.add_file_in(folder, name, name).unwrap();
                }
                drop(writer);
                let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
                if selected {
                    crate::app::dialog_tests::select(&mut mv, b"Docs");
                } else {
                    mv.current_dir_clus = folder;
                    mv.breadcrumbs.push(BreadcrumbEntry {
                        name: b"Docs".to_vec(),
                        clus: folder,
                    });
                }
                let host = tempfile::tempdir().unwrap();
                let destination = host.path().join("export");
                let err = export(&mut mv, selected, |default| {
                    assert_eq!(default, "Docs");
                    let mut writer = mount_image(path.to_owned(), 0).unwrap();
                    let relocated = writer
                        .img
                        .add_file_in_with_parent(folder, b"f", b"f")
                        .unwrap();
                    assert_ne!(relocated, folder);
                    Some(destination.clone())
                })
                .unwrap_err();
                assert!(err.contains("changed"), "{err}");
                assert_eq!(host.path().read_dir().unwrap().count(), 0);
                if selected {
                    crate::app::dialog_tests::select(&mut mv, b"Docs");
                } else {
                    let live = mv.img.stat("/Docs").unwrap().clus;
                    mv.current_dir_clus = live;
                    mv.breadcrumbs.last_mut().unwrap().clus = live;
                }
                export(&mut mv, selected, |_| Some(destination.clone())).unwrap();
                for name in ["a", "b", "c", "d", "e", "f"] {
                    assert_eq!(
                        std::fs::read(destination.join(name)).unwrap(),
                        name.as_bytes()
                    );
                }
            });
        }
    }

    #[test]
    fn read_only_folder_export_rechecks_raw_name_after_in_place_rename() {
        with_test_image(|path| {
            let mut writer = mount_image(path.to_owned(), 0).unwrap();
            let folder = writer.img.mkdir(b"X\xFE").unwrap();
            writer.img.add_file_in(folder, b"note", b"content").unwrap();
            drop(writer);

            let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            mv.current_dir_clus = folder;
            mv.breadcrumbs.push(BreadcrumbEntry {
                name: b"X\xFE".to_vec(),
                clus: folder,
            });
            let host = tempfile::tempdir().unwrap();
            let destination = host.path().join("export");
            let err = export(&mut mv, false, |default| {
                assert_eq!(default, "RedSea");
                let mut writer = mount_image(path.to_owned(), 0).unwrap();
                writer.img.rename_place(b"X\xFE", b"X\xFF").unwrap();
                Some(destination.clone())
            })
            .unwrap_err();
            assert!(err.contains("folder changed"), "{err}");
            assert_eq!(host.path().read_dir().unwrap().count(), 0);

            mv.breadcrumbs.last_mut().unwrap().name = b"X\xFF".to_vec();
            export(&mut mv, false, |_| Some(destination.clone())).unwrap();
            assert_eq!(std::fs::read(destination.join("note")).unwrap(), b"content");
        });
    }

    #[test]
    fn folder_export_needs_a_stable_reader_and_succeeds_after_the_editor_closes() {
        with_test_image(|path| {
            let mut writer = mount_image(path.to_owned(), 0).unwrap();
            writer.img.add_file(b"note", b"content").unwrap();
            let mut mv = mount_image_with_mode(path.to_owned(), 0, true).unwrap();
            let host = tempfile::tempdir().unwrap();
            let destination = host.path().join("export");
            assert!(export(&mut mv, false, |_| Some(destination.clone())).is_err());
            assert_eq!(host.path().read_dir().unwrap().count(), 0);
            drop(writer);
            export(&mut mv, false, |_| Some(destination.clone())).unwrap();
            assert_eq!(std::fs::read(destination.join("note")).unwrap(), b"content");
        });
    }
}
