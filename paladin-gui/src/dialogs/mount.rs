//! Volume selection and background scanning for the mount dialog.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use eframe::egui;
use egui::AtomExt as _;
use paladin_core::verify::{BootStatus, boot_status};
use paladin_core::{DetectedVolume, RedSeaImage, detect_volumes_while, open_image_for_stable_read};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum OffsetChoice {
    #[default]
    Unselected,
    Detected(u64),
    Manual,
}

#[derive(Default)]
pub(crate) enum Detection {
    #[default]
    Idle,
    Scanning(Scan),
    Ready(ScannedImage),
    Failed(String),
}

pub(crate) struct ScannedImage {
    // Keep the file open so its identity remains available even if the path
    // is replaced while the user is choosing a volume.
    pub file: File,
    pub volumes: Vec<ScannedVolume>,
}

pub(crate) struct ScannedVolume {
    pub volume: DetectedVolume,
    boot: Result<BootStatus, String>,
}

fn scan_image(path: &Path, active: impl Fn() -> bool) -> paladin_core::Result<ScannedImage> {
    let mut file = File::open(path)?;
    let detected = detect_volumes_while(&mut file, &active)?;
    let mut volumes = Vec::with_capacity(detected.len());
    if !detected.is_empty() && active() {
        // Only the boot checks need a stable reader. Never send its lock to
        // the dialog, which may immediately open the same image for editing.
        let reader = open_image_for_stable_read(path);
        for volume in detected {
            if !active() {
                break;
            }
            let boot = match &reader {
                Ok(reader) => inspect_boot(&file, reader, volume).map_err(|e| e.to_string()),
                Err(error) => Err(error.to_string()),
            };
            volumes.push(ScannedVolume { volume, boot });
        }
    }
    Ok(ScannedImage { file, volumes })
}

fn inspect_boot(
    scanned: &File,
    reader: &File,
    volume: DetectedVolume,
) -> paladin_core::Result<BootStatus> {
    let mut image = RedSeaImage::mount(reader.try_clone()?, volume.byte_offset)?;
    // The image may have been replaced or edited between discovery and locking.
    volume.validate_mount(scanned, &mut image)?;
    boot_status(&mut image)
}

impl Detection {
    pub fn selected_candidate(
        &self,
        choice: &OffsetChoice,
    ) -> Result<Option<(&File, DetectedVolume)>, String> {
        let OffsetChoice::Detected(offset) = choice else {
            return Ok(None);
        };
        if let Self::Ready(scanned) = self
            && let Some(row) = scanned
                .volumes
                .iter()
                .find(|v| v.volume.byte_offset == *offset)
        {
            return Ok(Some((&scanned.file, row.volume)));
        }
        Err("Rescan the image to select a detected volume.".into())
    }
}

pub(crate) struct Scan {
    result: mpsc::Receiver<Result<ScannedImage, String>>,
    // The worker holds a Weak reference. Replacing this scan or dropping
    // the dialog cancels it without making the UI wait for the thread.
    // Manual writable Open drops it early and waits for the reader to close.
    lifetime: Option<Arc<()>>,
}

#[derive(Default)]
pub(crate) struct MountForm {
    /// Owns the editing session until a replacement opens or Cancel restores it.
    pub previous: Option<Box<crate::state::MountedVolume>>,
    pub read_only: bool,
    pub path: Option<PathBuf>,
    pub choice: OffsetChoice,
    pub byte_offset_text: String,
    pub error: Option<String>,
    pub detection: Detection,
}

impl MountForm {
    pub fn select_image(&mut self, path: PathBuf, ctx: &egui::Context) {
        *self = Self {
            previous: self.previous.take(),
            read_only: self.read_only,
            path: Some(path.clone()),
            ..Self::default()
        };
        let (send, result) = mpsc::channel();
        let lifetime = Arc::new(());
        let active = Arc::downgrade(&lifetime);
        let ctx = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("volume-detection".into())
            .spawn(move || {
                let scanned =
                    scan_image(&path, || active.strong_count() != 0).map_err(|e| e.to_string());
                if send.send(scanned).is_ok() {
                    ctx.request_repaint();
                }
            });
        self.detection = match worker {
            Ok(_) => Detection::Scanning(Scan {
                result,
                lifetime: Some(lifetime),
            }),
            Err(e) => Detection::Failed(e.to_string()),
        };
    }

    /// Return true when a deferred manual Open can take the writer lock.
    pub fn poll_detection(&mut self) -> bool {
        let Detection::Scanning(scan) = &self.detection else {
            return false;
        };
        let result = match scan.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("The scan stopped unexpectedly.".into()),
        };
        if scan.lifetime.is_none() {
            self.detection = Detection::Idle;
            return true;
        }
        self.detection = match result {
            Ok(scanned) => {
                if let [only] = scanned.volumes.as_slice()
                    && self.choice == OffsetChoice::Unselected
                {
                    let offset = only.volume.byte_offset;
                    self.choice = OffsetChoice::Detected(offset);
                    self.byte_offset_text = format!("0x{offset:X}");
                }
                Detection::Ready(scanned)
            }
            Err(e) => Detection::Failed(e),
        };
        false
    }

    /// Cancel an active scan before a manual writable open, without waiting
    /// on the UI thread. The worker requests a repaint after dropping its lock.
    pub fn defer_manual_open(&mut self) -> bool {
        if !self.read_only
            && self.choice == OffsetChoice::Manual
            && self.selected_offset().is_ok()
            && let Detection::Scanning(scan) = &mut self.detection
        {
            scan.lifetime = None;
            return true;
        }
        false
    }

    pub fn selected_offset(&self) -> Result<u64, String> {
        match self.choice {
            OffsetChoice::Detected(offset) => Ok(offset),
            OffsetChoice::Manual => parse_byte_offset(&self.byte_offset_text)
                .map_err(|e| format!("Invalid byte offset ({e})")),
            OffsetChoice::Unselected => Err("Choose a volume or enter its byte offset.".into()),
        }
    }

    pub fn can_open(&self) -> bool {
        self.path.is_some()
            && match self.choice {
                OffsetChoice::Unselected => false,
                OffsetChoice::Detected(_) => true,
                OffsetChoice::Manual => !self.byte_offset_text.trim().is_empty(),
            }
    }

    pub fn show_volume_options(&mut self, ui: &mut egui::Ui) {
        match &self.detection {
            Detection::Idle => {}
            Detection::Scanning(scan) if scan.lifetime.is_none() => {
                ui.label("Opening volume…");
                return;
            }
            Detection::Scanning(_) => {
                ui.label("Searching for RedSea volumes…");
            }
            Detection::Failed(error) => {
                ui.label(format!("Couldn’t scan this image. {error}"));
                ui.label("You can enter a byte offset manually.");
            }
            Detection::Ready(scanned) if scanned.volumes.is_empty() => {
                ui.label("No RedSea volumes found. You can enter a byte offset manually.");
            }
            Detection::Ready(scanned) => {
                let volumes = &scanned.volumes;
                ui.label(if volumes.len() == 1 {
                    "Detected volume"
                } else {
                    "Choose a RedSea volume"
                });
                let row_height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical().max_height(140.0).show_rows(
                    ui,
                    row_height,
                    volumes.len(),
                    |ui, rows| {
                        for ScannedVolume { volume, boot } in &volumes[rows] {
                            let offset = volume.byte_offset;
                            // Reserve the same space for geometry on every row, so the
                            // indicators align even when offsets have different lengths.
                            let geometry =
                                format!("0x{offset:X}  ·  {} sectors", volume.boot.sects);
                            let label = geometry
                                .as_str()
                                .atom_size(egui::vec2(268.0, row_height))
                                .atom_max_width(268.0)
                                .atom_align(egui::Align2::LEFT_CENTER);
                            let (icon, status, detail) =
                                crate::app::status::boot_indicator(ui, Some(boot.as_ref()));
                            if ui
                                .radio_value(
                                    &mut self.choice,
                                    OffsetChoice::Detected(offset),
                                    (label, icon, status),
                                )
                                .on_hover_text(format!("{geometry}\n{detail}"))
                                .changed()
                            {
                                self.byte_offset_text = format!("0x{offset:X}");
                                self.error = None;
                            }
                        }
                    },
                );
            }
        }
        if ui
            .radio_value(
                &mut self.choice,
                OffsetChoice::Manual,
                "Enter offset manually",
            )
            .changed()
        {
            self.error = None;
        }
        if self.choice == OffsetChoice::Manual {
            ui.label("Volume byte offset (decimal or hexadecimal)");
            let offset = ui.add(
                egui::TextEdit::singleline(&mut self.byte_offset_text)
                    .hint_text("e.g. 45056 or 0xB000")
                    .desired_width(200.0),
            );
            if offset.changed() {
                self.error = None;
            }
        }
    }
}

/// Accept decimal or 0x-prefixed hexadecimal offsets, including unaligned values.
pub(crate) fn parse_byte_offset(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty".to_string());
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|e| e.to_string())
    } else {
        s.parse::<u64>().map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_write_waits_for_scan_cancellation_without_blocking_the_dialog() {
        let (send, result) = mpsc::channel();
        let lifetime = Arc::new(());
        let worker = Arc::downgrade(&lifetime);
        let mut form = MountForm {
            detection: Detection::Scanning(Scan {
                result,
                lifetime: Some(lifetime),
            }),
            choice: OffsetChoice::Manual,
            byte_offset_text: "0x25".into(),
            read_only: true,
            ..Default::default()
        };
        assert!(!form.defer_manual_open());
        assert!(worker.upgrade().is_some());
        form.read_only = false;
        assert!(form.defer_manual_open());
        assert!(worker.upgrade().is_none());
        assert!(!form.poll_detection());
        send.send(Err("scan cancelled".into())).unwrap();
        assert!(form.poll_detection());
        assert!(!form.poll_detection());
        assert_eq!(form.selected_offset().unwrap(), 37);
        assert!(form.error.is_none());
    }
}
