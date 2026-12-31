//! Create a new disc image while retaining the current workspace and its image lock.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;
use paladin_core::iso::{self, DEFAULT_CAPACITY_MIB, MAX_CAPACITY_MIB, VOLUME_BYTE_OFFSET};

use super::{Transition, mount_image};
use crate::state::MountedVolume;
mod recipe_ui;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    RedSea,
    Bootable,
    Standard,
}

enum Source {
    Blank(u32),
    Template(PathBuf, Option<u32>),
    Folder(PathBuf),
    Project(iso::BootRecipe, bool),
}

impl Source {
    fn create(&self, path: &Path) -> paladin_core::Result<()> {
        match self {
            Self::Blank(size) => iso::create_data_iso(path, *size),
            Self::Template(template, None) => iso::create_bootable_iso(template, path),
            Self::Template(template, Some(size)) => {
                iso::create_bootable_iso_with_capacity(template, path, *size)
            }
            Self::Folder(folder) => iso::create_standard_iso(folder, path),
            Self::Project(recipe, replace) => recipe.build(path, *replace),
        }
    }
}

enum Stage {
    Editing,
    Creating(PathBuf, mpsc::Receiver<Result<(), String>>),
    Created(PathBuf),
}

pub(crate) struct IsoForm {
    pub(super) previous: Option<Box<MountedVolume>>,
    kind: Kind,
    capacity: String,
    template: Option<PathBuf>,
    template_min_mib: Option<u64>,
    boot_capacity: String,
    project: recipe_ui::ProjectForm,
    folder: Option<PathBuf>,
    stage: Stage,
    error: Option<String>,
}

impl IsoForm {
    pub(super) fn new(previous: Option<Box<MountedVolume>>) -> Self {
        Self {
            previous,
            kind: Kind::RedSea,
            capacity: DEFAULT_CAPACITY_MIB.to_string(),
            template: None,
            template_min_mib: None,
            boot_capacity: String::new(),
            project: recipe_ui::ProjectForm::default(),
            folder: None,
            stage: Stage::Editing,
            error: None,
        }
    }

    fn source(&self) -> Option<Source> {
        match self.kind {
            Kind::RedSea => parse_capacity(&self.capacity).map(Source::Blank),
            Kind::Bootable => {
                let template = self.template.as_ref()?;
                let minimum = self.template_min_mib.unwrap_or(1);
                let capacity = if self.boot_capacity.trim().is_empty() {
                    None
                } else {
                    Some(parse_capacity(&self.boot_capacity).filter(|n| u64::from(*n) >= minimum)?)
                };
                if self.project.folder.is_some() {
                    self.project
                        .recipe(template, capacity)
                        .map(|r| Source::Project(r, self.project.replace))
                } else {
                    Some(Source::Template(template.clone(), capacity))
                }
            }
            Kind::Standard => self.folder.clone().map(Source::Folder),
        }
    }

    fn select_template(&mut self, path: PathBuf) {
        // Only read the boot sector here. The worker validates the selected
        // distribution again before publishing an ISO.
        self.template_min_mib = std::fs::File::open(&path)
            .ok()
            .and_then(|file| paladin_core::RedSeaImage::mount(file, VOLUME_BYTE_OFFSET).ok())
            // A MiB holds 2048 RedSea sectors of 512 bytes.
            .map(|image| image.boot().sects.unsigned_abs().div_ceil(2048));
        self.template = Some(path);
        self.error = None;
    }

    fn protect_recipe(&mut self, recipe: &mut iso::BootRecipe) -> paladin_core::Result<()> {
        if let Some(previous) = &mut self.previous {
            recipe.protect_mounted_image(&mut previous.img)?;
        }
        Ok(())
    }

    fn start(&mut self, ctx: &egui::Context, path: PathBuf, mut source: Source) {
        if let Source::Project(recipe, true) = &mut source
            && let Err(error) = self.protect_recipe(recipe)
        {
            self.error = Some(error.to_string());
            return;
        }
        let (send, result) = mpsc::channel();
        let output = path.clone();
        let ctx = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("create-iso".into())
            .spawn(move || {
                let result = source.create(&output).map_err(|err| err.to_string());
                if send.send(result).is_ok() {
                    ctx.request_repaint();
                }
            });
        match worker {
            Ok(_) => {
                self.stage = Stage::Creating(path, result);
                self.error = None;
            }
            Err(err) => self.error = Some(format!("Could not start ISO creation: {err}")),
        }
    }

    fn poll(&mut self) -> Option<Transition> {
        let Stage::Creating(path, receiver) = &self.stage else {
            return None;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("ISO creation stopped unexpectedly.".into())
            }
        };
        if let Err(err) = result {
            self.error = Some(format!("Could not create {}: {err}", path.display()));
            self.stage = Stage::Editing;
            return None;
        }
        if self.kind != Kind::Standard
            && let Some(open) = open_created_iso(path, &mut self.error)
        {
            return Some(open);
        }
        self.stage = Stage::Created(path.clone());
        None
    }

    pub(super) fn show(&mut self, ctx: &egui::Context) -> Option<Transition> {
        if let Some(transition) = self.poll() {
            ctx.request_repaint();
            return Some(transition);
        }
        egui::Modal::new(egui::Id::unique("create_iso"))
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading("Create ISO");
                ui.add_space(6.0);
                match &self.stage {
                    Stage::Creating(path, _) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Creating ISO…");
                        });
                        ui.label(path.display().to_string());
                    }
                    Stage::Created(path) => {
                        ui.label("Created ISO");
                        ui.label(path.display().to_string());
                        if let Some(err) = &self.error {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                            if ui.button("Retry open").clicked() {
                                return open_created_iso(path, &mut self.error);
                            }
                        }
                        if ui.button("Done").clicked() {
                            return Some(Transition::CloseCreateIso);
                        }
                    }
                    Stage::Editing => return self.edit(ctx, ui),
                }
                None
            })
            .inner
    }

    fn options(&mut self, ui: &mut egui::Ui) -> (&'static str, &'static str) {
        for (value, label) in [
            (Kind::RedSea, "Blank RedSea data ISO"),
            (Kind::Bootable, "Bootable TempleOS ISO"),
            (Kind::Standard, "Standard data ISO from folder"),
        ] {
            if ui.radio_value(&mut self.kind, value, label).changed() {
                self.error = None;
            }
        }
        ui.separator();
        match self.kind {
            Kind::RedSea => {
                ui.label("Open a new, empty RedSea volume for editing. This disc is nonbootable.");
                if capacity_field(ui, &mut self.capacity, "") {
                    self.error = None;
                }
                ui.weak(format!(
                    "Enter a whole number from 1 to {MAX_CAPACITY_MIB}."
                ));
                ("Create and open…", "redsea.iso")
            }
            Kind::Bootable => {
                ui.label("Create an editable bootable disc from a TempleOS distribution ISO.");
                if ui.button("Choose source ISO…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("TempleOS ISO", &["iso"])
                        .pick_file()
                {
                    self.select_template(path);
                }
                if let Some(path) = &self.template {
                    ui.label(path.display().to_string());
                }
                if capacity_field(ui, &mut self.boot_capacity, "Source size") {
                    self.error = None;
                }
                ui.weak("Leave blank to keep the source size. Enter a larger total capacity to add free space.");
                if let Some(min) = self.template_min_mib {
                    if min > u64::from(MAX_CAPACITY_MIB) {
                        ui.weak("The source exceeds the maximum resizable capacity.");
                    } else {
                        ui.weak(format!("Choose a whole number from {min} to {MAX_CAPACITY_MIB} MiB for this source."));
                    }
                }
                self.project_controls(ui);
                ("Create and open…", "templeos-copy.iso")
            }
            Kind::Standard => {
                ui.label("Write the contents of a host folder to an ISO 9660 data disc.");
                if ui.button("Choose source folder…").clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_folder()
                {
                    self.folder = Some(path);
                    self.error = None;
                }
                if let Some(path) = &self.folder {
                    ui.label(path.display().to_string());
                }
                ("Create…", "data.iso")
            }
        }
    }

    fn edit(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) -> Option<Transition> {
        let (button_label, filename) = egui::ScrollArea::vertical()
            .max_height((ctx.content_rect().height() - 185.0).max(120.0))
            .show(ui, |ui| self.options(ui))
            .inner;
        if let Some(err) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let source = self.source();
            if ui
                .add_enabled(source.is_some(), egui::Button::new(button_label))
                .clicked()
                && let Some(source) = source
                && let Some(path) = rfd::FileDialog::new()
                    .set_title("Save boot or data ISO")
                    .add_filter("Disc image", &["iso"])
                    .set_file_name(filename)
                    .save_file()
            {
                self.start(ctx, path, source);
            }
            ui.button("Cancel")
                .clicked()
                .then_some(Transition::CloseCreateIso)
        })
        .inner
    }
}

fn parse_capacity(text: &str) -> Option<u32> {
    text.trim()
        .parse()
        .ok()
        .filter(|n| (1..=MAX_CAPACITY_MIB).contains(n))
}

fn capacity_field(ui: &mut egui::Ui, value: &mut String, hint: &str) -> bool {
    ui.horizontal(|ui| {
        let label = ui.label("RedSea capacity (MiB)");
        ui.add(
            egui::TextEdit::singleline(value)
                .desired_width(90.0)
                .hint_text(hint),
        )
        .labelled_by(label.id)
        .changed()
    })
    .inner
}

fn open_created_iso(path: &Path, error: &mut Option<String>) -> Option<Transition> {
    match mount_image(path.to_owned(), VOLUME_BYTE_OFFSET) {
        Ok(volume) => Some(Transition::OpenCreatedIso(Box::new(volume))),
        Err(err) => {
            *error = Some(format!("Could not open the new RedSea volume. {err}"));
            None
        }
    }
}
