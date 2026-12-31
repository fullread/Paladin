use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use super::RedSeaImage;
use crate::{Result, open_image_for_edit, open_image_for_stable_read};

impl RedSeaImage<File> {
    /// Reopen this volume on a read handle that excludes other Paladin writers.
    ///
    /// # Errors
    /// Returns an error if the file is being edited, the path identifies a different
    /// file, or the selected volume cannot be read.
    pub fn reopen_for_stable_inspection(&self, path: &Path) -> Result<Self> {
        self.mount_same_file(open_image_for_stable_read(path)?)
    }

    /// Copy the entire backing image to a new file and open the same volume for editing.
    /// The copy uses fresh host permissions and holds its own editor lock on success.
    ///
    /// # Errors
    /// Returns an error if the source is being edited, changes during the copy,
    /// the destination already exists, or reading, publishing or opening the copy fails.
    pub fn create_editable_copy(&self, source_path: &Path, destination: &Path) -> Result<Self> {
        let mut source = self.reopen_for_stable_inspection(source_path)?;
        if source.boot() != self.boot() {
            return Err(io::Error::other("source volume changed since it was mounted").into());
        }
        source.source.rewind()?;
        let before = source.source.metadata()?;
        let staged = crate::iso::publish_new_image(destination, |output, staging_path| {
            let length = before.len();
            let copied = io::copy(&mut (&mut source.source).take(length), output)?;
            let after = source.source.metadata()?;
            if copied != length
                || after.len() != length
                || before.modified()? != after.modified()?
            {
                return Err(io::Error::other("source image changed during the copy").into());
            }
            // Keep a read handle through publication so the installed path can be checked
            // while its new, exclusive editor handle is held, including on Windows.
            let staged = Self::mount(File::open(staging_path)?, self.volume_byte_offset)?;
            if !staged.is_mounted_file(output)? {
                return Err(io::Error::other("staging file changed during the copy").into());
            }
            Ok(staged)
        })?;
        staged.mount_same_file(open_image_for_edit(destination)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iso::{VOLUME_BYTE_OFFSET, create_data_iso};
    use std::fs;

    #[test]
    fn copy_requires_the_mounted_file_and_a_stable_reader() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("original.iso");
        let other = dir.path().join("other.iso");
        let destination = dir.path().join("copy.iso");
        create_data_iso(&source, 1).unwrap();
        fs::copy(&source, &other).unwrap();
        let mounted = RedSeaImage::mount(File::open(&source).unwrap(), VOLUME_BYTE_OFFSET).unwrap();

        assert!(mounted.create_editable_copy(&other, &destination).is_err());
        let writer = open_image_for_edit(&source).unwrap();
        assert!(mounted.create_editable_copy(&source, &destination).is_err());
        assert!(!destination.exists());
        drop(writer);

        let mut copy = mounted.create_editable_copy(&source, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), fs::read(&source).unwrap());
        assert_eq!(
            open_image_for_edit(&destination).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        copy.add_file(b"CopyOnly", b"edit").unwrap();
        assert_eq!(copy.open("/CopyOnly").unwrap(), b"edit");
        drop(copy);
        let edited = fs::read(&destination).unwrap();
        assert!(mounted.create_editable_copy(&source, &destination).is_err());
        assert_eq!(fs::read(destination).unwrap(), edited);
    }
}
