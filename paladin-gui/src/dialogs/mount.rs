//! Volume selection and background scanning for the mount dialog.

use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui;
use paladin_core::{DetectedVolume, detect_volumes_while};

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
    pub volumes: Vec<DetectedVolume>,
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
            && let Some(volume) = scanned.volumes.iter().find(|v| v.byte_offset == *offset)
        {
            return Ok(Some((&scanned.file, *volume)));
        }
        Err("Rescan the image to select a detected volume.".into())
    }
}

pub(crate) struct Scan {
    result: mpsc::Receiver<Result<ScannedImage, String>>,
    // The worker holds a Weak reference. Replacing this scan or dropping
    // the dialog cancels it without making the UI wait for the thread.
    _lifetime: Arc<()>,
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
                let scanned = File::open(path)
                    .map_err(|e| e.to_string())
                    .and_then(|mut file| {
                        detect_volumes_while(&mut file, || active.strong_count() != 0)
                            .map(|volumes| ScannedImage { file, volumes })
                            .map_err(|e| e.to_string())
                    });
                if send.send(scanned).is_ok() {
                    ctx.request_repaint();
                }
            });
        self.detection = match worker {
            Ok(_) => Detection::Scanning(Scan {
                result,
                _lifetime: lifetime,
            }),
            Err(e) => Detection::Failed(e.to_string()),
        };
    }

    pub fn poll_detection(&mut self) {
        let Detection::Scanning(scan) = &self.detection else {
            return;
        };
        let result = match scan.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("The scan stopped unexpectedly.".into()),
        };
        self.detection = match result {
            Ok(scanned) => {
                if let [only] = scanned.volumes.as_slice()
                    && self.choice == OffsetChoice::Unselected
                {
                    self.choice = OffsetChoice::Detected(only.byte_offset);
                    self.byte_offset_text = format!("0x{:X}", only.byte_offset);
                }
                Detection::Ready(scanned)
            }
            Err(e) => Detection::Failed(e),
        };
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
                        for volume in &volumes[rows] {
                            let offset = volume.byte_offset;
                            let label = format!("0x{offset:X}  ·  {} sectors", volume.boot.sects);
                            if ui
                                .radio_value(
                                    &mut self.choice,
                                    OffsetChoice::Detected(offset),
                                    label,
                                )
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
