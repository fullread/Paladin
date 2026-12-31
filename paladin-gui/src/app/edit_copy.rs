//! Copy a mounted read-only container to a new file for editing.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;
use paladin_core::RedSeaImage;

use crate::state::{MountedVolume, PendingAction, validate_folder_trail};

pub(crate) struct CopyJob {
    destination: PathBuf,
    result: Receiver<Result<RedSeaImage<File>, String>>,
}

pub(super) fn edit_a_copy(
    mv: &mut MountedVolume,
    choose: impl FnOnce(&OsStr) -> Option<PathBuf>,
) -> Result<(), String> {
    if !mv.read_only || mv.pending.is_some() {
        return Ok(());
    }
    let mut suggested = OsString::from(mv.path.file_stem().unwrap_or(OsStr::new("RedSea")));
    suggested.push(" - copy");
    if let Some(extension) = mv.path.extension() {
        suggested.push(".");
        suggested.push(extension);
    }
    let Some(destination) = choose(&suggested) else {
        return Ok(());
    };

    // A read-only browsing session can coexist with an editor. Hold a stable
    // view from the time we check the open folder until the copy is complete.
    let mut source = mv
        .img
        .reopen_for_stable_inspection(&mv.path)
        .map_err(|e| e.to_string())?;
    let original_path = mv.path.clone();
    let folder = mv.current_dir_clus;
    let trail = mv.breadcrumbs.clone();
    let output = destination.clone();
    let (sender, result) = mpsc::channel();
    std::thread::Builder::new()
        .name("edit-image-copy".into())
        .spawn(move || {
            let image = validate_folder_trail(&mut source, folder, &trail).and_then(|_| {
                source
                    .create_editable_copy(&original_path, &output)
                    .map_err(|e| e.to_string())
            });
            let _ = sender.send(image);
        })
        .map_err(|e| e.to_string())?;
    mv.pending = Some(PendingAction::EditCopy(CopyJob {
        destination,
        result,
    }));
    Ok(())
}

pub(super) fn poll(mv: &mut MountedVolume) {
    let Some(PendingAction::EditCopy(job)) = &mut mv.pending else {
        return;
    };
    let result = match job.result.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Err("Copying the image was interrupted.".into()),
    };
    match result {
        Ok(image) => {
            let mut copy = super::mounted_volume(
                std::mem::take(&mut job.destination),
                mv.volume_byte_offset,
                image,
                false,
            );
            copy.current_dir_clus = mv.current_dir_clus;
            copy.breadcrumbs = std::mem::take(&mut mv.breadcrumbs);
            copy.show_deleted = mv.show_deleted;
            *mv = copy;
        }
        Err(message) => {
            mv.pending = Some(PendingAction::ConversionError {
                title: "Edit a copy failed",
                message,
            });
        }
    }
}

pub(super) fn show(ctx: &egui::Context, mv: &mut MountedVolume) {
    poll(mv);
    if let Some(PendingAction::EditCopy(job)) = &mv.pending {
        egui::Modal::new(egui::Id::unique("edit_image_copy")).show(ctx, |ui| {
            ui.heading("Edit a copy");
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Copying to {}", job.destination.display()));
            });
        });
    } else {
        ctx.request_repaint();
    }
}
