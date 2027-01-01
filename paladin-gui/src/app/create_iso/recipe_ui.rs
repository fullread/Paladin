use std::path::{Path, PathBuf};

use eframe::egui;
use paladin_core::iso::BootRecipe;

use super::{IsoForm, Source};

#[derive(Default)]
pub(super) struct ProjectForm {
    pub(super) folder: Option<PathBuf>,
    pub(super) replace: bool,
    destination: String,
    loaded: Option<BootRecipe>,
    notice: Option<String>,
}

impl ProjectForm {
    pub(super) fn recipe(&self, template: &Path, capacity: Option<u32>) -> Option<BootRecipe> {
        let folder = self.folder.as_ref()?;
        if !self.destination.starts_with('/') || self.destination.len() < 2 {
            return None;
        }
        let mut recipe = self.loaded.clone().unwrap_or_else(|| {
            BootRecipe::new(
                template.to_owned(),
                capacity,
                folder.clone(),
                self.destination.clone(),
            )
        });
        recipe.template = template.to_owned();
        recipe.capacity_mib = capacity;
        recipe.project_folder.clone_from(folder);
        recipe.destination.clone_from(&self.destination);
        Some(recipe)
    }
}

impl IsoForm {
    pub(super) fn save_recipe(
        &mut self,
        mut recipe: BootRecipe,
        path: &Path,
    ) -> paladin_core::Result<()> {
        self.protect_recipe(&mut recipe)?;
        recipe.save(path)?;
        self.project.loaded = Some(BootRecipe::load(path)?);
        self.project.notice = Some(format!("Saved {}", path.display()));
        self.error = None;
        Ok(())
    }

    pub(super) fn load_recipe(&mut self, path: &Path) -> paladin_core::Result<()> {
        let recipe = BootRecipe::load(path)?;
        self.select_template(recipe.template.clone());
        self.boot_capacity = recipe
            .capacity_mib
            .map(|n| n.to_string())
            .unwrap_or_default();
        self.project.folder = Some(recipe.project_folder.clone());
        self.project.destination.clone_from(&recipe.destination);
        self.project.loaded = Some(recipe);
        self.project.replace = false;
        self.project.notice = None;
        Ok(())
    }

    pub(super) fn project_controls(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Choose project folder…").clicked()
                && let Some(folder) = rfd::FileDialog::new().pick_folder()
            {
                if self.project.destination.is_empty() {
                    self.project.destination = format!(
                        "/Home/{}",
                        folder
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("MyProject")
                    );
                }
                self.project.folder = Some(folder);
                self.project.notice = None;
                self.error = None;
            }
            if self.project.folder.is_some() && ui.button("Clear project").clicked() {
                self.project = ProjectForm::default();
            }
        });
        if let Some(folder) = &self.project.folder {
            ui.label(folder.display().to_string());
            let label = ui.label("New folder inside the ISO");
            if ui
                .text_edit_singleline(&mut self.project.destination)
                .labelled_by(label.id)
                .changed()
            {
                self.project.notice = None;
                self.error = None;
            }
            ui.checkbox(
                &mut self.project.replace,
                "Allow replacing the selected output ISO",
            );
        }
        ui.horizontal(|ui| {
            if ui.button("Load recipe…").clicked()
                && let Some(path) =
                    crate::app::picker::open("Paladin build recipe", &["json"]).pick_file()
                && let Err(e) = self.load_recipe(&path)
            {
                self.error = Some(e.to_string());
            }
            let recipe = self.source();
            if ui
                .add_enabled(
                    matches!(recipe, Some(Source::Project(..))),
                    egui::Button::new("Save recipe…"),
                )
                .clicked()
                && let Some(Source::Project(recipe, _)) = recipe
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Paladin build recipe", &["json"])
                    .set_file_name("templeos-build.json")
                    .save_file()
                && let Err(error) = self.save_recipe(recipe, &path)
            {
                self.error = Some(error.to_string());
            }
        });
        if let Some(message) = &self.project.notice {
            ui.weak(message);
        }
    }
}
