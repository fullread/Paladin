use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{VOLUME_BYTE_OFFSET, bootable, check_capacity, publish_image};
use crate::{RedSeaImage, Result, transfer};

/// Saved inputs for building a bootable TempleOS disc from a distribution and a project.
/// Relative host inputs resolve against the recipe's directory. Absolute inputs retain their paths.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BootRecipe {
    /// Source bootable distribution ISO.
    pub template: PathBuf,
    /// Total RedSea capacity. An omitted value retains the source capacity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_mib: Option<u32>,
    /// Host directory whose contents will be imported.
    pub project_folder: PathBuf,
    /// Absolute name of the new directory inside RedSea, including its final component.
    pub destination: String,
    #[serde(skip)]
    origin: Option<PathBuf>,
    #[serde(skip)]
    mounted_image: Option<Arc<same_file::Handle>>,
}

fn bad(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn saved_input(input: &Path, parent: &Path) -> PathBuf {
    let Ok(relative) = input.strip_prefix(parent) else {
        return input.to_path_buf();
    };
    if relative.as_os_str().is_empty() {
        return PathBuf::from(".");
    }
    // Windows accepts either separator. On Unix a backslash is part of the name.
    #[cfg(windows)]
    if let Some(path) = relative.to_str() {
        return PathBuf::from(path.replace('\\', "/"));
    }
    relative.to_path_buf()
}

impl BootRecipe {
    /// Define a build using host paths relative to the current working directory or absolute paths.
    #[must_use]
    pub fn new(
        template: PathBuf,
        capacity_mib: Option<u32>,
        project_folder: PathBuf,
        destination: String,
    ) -> Self {
        Self {
            template,
            capacity_mib,
            project_folder,
            destination,
            origin: None,
            mounted_image: None,
        }
    }

    /// Keep this mounted image and its aliases out of recipe and ISO output destinations.
    /// The protection applies to this build session and is omitted from saved recipes.
    ///
    /// # Errors
    /// Returns an I/O error if the mounted file's identity cannot be captured.
    pub fn protect_mounted_image(&mut self, image: &mut RedSeaImage<File>) -> Result<()> {
        let (source, _) = image.inspection_source();
        self.mounted_image = Some(Arc::new(same_file::Handle::from_file(source.try_clone()?)?));
        Ok(())
    }

    fn check_mounted_image(&self, existing: &same_file::Handle) -> Result<()> {
        if self.mounted_image.as_deref() == Some(existing) {
            return Err(
                bad("The output refers to the mounted image. Choose another filename.").into(),
            );
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if let Some(n) = self.capacity_mib {
            check_capacity(n)?;
        }
        if self.project_folder.as_os_str().is_empty() || self.template.as_os_str().is_empty() {
            return Err(bad("choose a source ISO and a project folder").into());
        }
        if !self.destination.strip_prefix('/').is_some_and(|path| {
            path.split('/')
                .all(|s| !matches!(s, "" | "." | "..") && !s.contains('\0'))
        }) {
            return Err(
                bad("choose an absolute RedSea folder path such as /Home/MyProject").into(),
            );
        }
        Ok(())
    }

    /// Read a JSON recipe and resolve its host paths.
    ///
    /// # Errors
    /// Returns an error for an unreadable file, unknown field or invalid recipe.
    pub fn load(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let mut input = BufReader::new(File::open(&path)?);
        if input.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
            input.consume(3);
        }
        let mut recipe: Self = serde_json::from_reader(input)
            .map_err(|err| bad(format!("invalid build recipe: {err}")))?;
        recipe.validate()?;
        let parent = path.parent().ok_or_else(|| bad("recipe must be a file"))?;
        recipe.template = parent.join(recipe.template);
        recipe.project_folder = parent.join(recipe.project_folder);
        recipe.origin = Some(path);
        Ok(recipe)
    }

    /// Atomically save the current settings as JSON. Paths beneath the recipe's folder
    /// are saved relative to it with forward slash separators so the files
    /// can move together between Windows and Linux.
    ///
    /// # Errors
    /// Returns an error for invalid settings, missing inputs or an unwritable destination.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let template = self.template.canonicalize()?;
        let folder = self.project_folder.canonicalize()?;
        if !template.is_file() || !folder.is_dir() {
            return Err(bad("choose a source ISO file and a project directory").into());
        }
        let portable = Self {
            template: saved_input(&template, &parent),
            project_folder: saved_input(&folder, &parent),
            ..self.clone()
        };
        publish_image(path, true, |file, _, existing| {
            if let Some(original) = existing {
                self.check_mounted_image(original)?;
                if original == &same_file::Handle::from_path(&template)? {
                    return Err(bad("the recipe and source ISO require separate files").into());
                }
            }
            serde_json::to_writer_pretty(&mut *file, &portable).map_err(io::Error::from)?;
            file.write_all(b"\n")?;
            Ok(())
        })
    }

    /// Build a fresh distribution copy, import the project, and validate the boot references
    /// before publication. Set `replace` to allow overwriting an existing output.
    /// An existing output inside the project must be a bootable TempleOS ISO.
    ///
    /// # Errors
    /// Returns an error if the inputs are invalid, the in-image destination exists, there
    /// is insufficient space, or the build cannot be published. Failures discard the staged ISO.
    pub fn build(&self, output: &Path, replace: bool) -> Result<()> {
        self.validate()?;
        publish_image(output, replace, |file, _, mut previous| {
            if let Some(original) = previous.as_deref() {
                self.check_mounted_image(original)?;
                self.check_separate_inputs(original)?;
            }
            if let Some(n) = self.capacity_mib {
                bootable::copy_template_with_capacity(&self.template, file, n)?;
            } else {
                bootable::copy_template(&self.template, file)?;
            }
            let staging = same_file::Handle::from_file(file.try_clone()?)?;
            let mut image = RedSeaImage::mount(&mut *file, VOLUME_BYTE_OFFSET)?;
            transfer::import_folder_excluding(
                &mut image,
                &self.project_folder,
                &self.destination,
                &mut |path, entry| {
                    if entry == &staging {
                        return Ok(true);
                    }
                    // Only a previous bootable output can be skipped and replaced.
                    // Compare open files so aliases of a project source are protected too.
                    if let Some(original) = previous.as_deref_mut()
                        && entry == original
                    {
                        bootable::check(original.as_file_mut()).map_err(|error| {
                            bad(format!(
                                "cannot replace project file {}: expected a bootable TempleOS ISO ({error})",
                                path.display()
                            ))
                        })?;
                        return Ok(true);
                    }
                    Ok(false)
                },
            )?;
            bootable::check(file)
        })
    }

    fn check_separate_inputs(&self, original: &same_file::Handle) -> Result<()> {
        let same_recipe = match &self.origin {
            Some(path) if path.try_exists()? => original == &same_file::Handle::from_path(path)?,
            _ => false,
        };
        if same_recipe || original == &same_file::Handle::from_path(&self.template)? {
            return Err(bad("the output must be separate from the source ISO and recipe").into());
        }

        Ok(())
    }
}
