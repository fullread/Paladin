//! Host file access for editing images and publishing exports.

use std::fs::{self, File};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::Result;

#[cfg(not(windows))]
fn try_write_lock(file: &File, busy_message: &'static str) -> io::Result<()> {
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, busy_message),
        fs::TryLockError::Error(error) => error,
    })
}

#[cfg(unix)]
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Open an existing image for editing and hold its writer lock until the
/// returned file is closed. Ordinary read-only handles can still browse the
/// image and may observe edits in progress. For a consistent view, acquire
/// [`open_image_for_stable_read`] after the editor closes.
///
/// # Errors
/// Returns an I/O error if read/write access is denied or locking fails.
/// Another editor or an active stable reader can cause [`io::ErrorKind::WouldBlock`].
pub fn open_image_for_edit(path: &Path) -> io::Result<File> {
    const BUSY: &str = "image is already in use for editing";
    let mut options = File::options();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        options
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_err(|error| {
                if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                    io::Error::new(io::ErrorKind::WouldBlock, BUSY)
                } else {
                    error
                }
            })
    }
    #[cfg(not(windows))]
    {
        let file = options.open(path)?;
        try_write_lock(&file, BUSY)?;
        // An export could have replaced the path between open and lock acquisition.
        #[cfg(unix)]
        if !same_inode(&file.metadata()?, &fs::metadata(path)?) {
            return Err(io::Error::other("image changed while opening for editing"));
        }
        Ok(file)
    }
}

/// Open an image for reading while excluding Paladin writers until the handle closes.
/// Multiple stable readers can share the image. The CLI uses this lock for
/// `cat`, `extract`, `verify`, and the boot checks in `info` and `volumes`.
///
/// # Errors
/// An active Paladin editor causes [`io::ErrorKind::WouldBlock`]. Other open
/// and locking errors propagate as I/O errors.
pub fn open_image_for_stable_read(path: &Path) -> io::Result<File> {
    const BUSY: &str = "image is open for editing";
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_err(|error| {
                if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                    io::Error::new(io::ErrorKind::WouldBlock, BUSY)
                } else {
                    error
                }
            })
    }
    #[cfg(not(windows))]
    {
        let file = File::open(path)?;
        file.try_lock_shared().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, BUSY),
            fs::TryLockError::Error(error) => error,
        })?;
        Ok(file)
    }
}

pub(crate) fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT, including junctions
    };
    #[cfg(not(windows))]
    let is_link = metadata.is_symlink();
    if is_link || !(metadata.is_file() || metadata.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported link or special file: {}", path.display()),
        ));
    }
    Ok(metadata)
}

/// Identity and metadata captured for a regular file in a host folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(any(unix, windows))]
    id: (u64, u64),
}

impl FileStamp {
    pub(crate) fn read(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        #[cfg(unix)]
        let id = (meta.dev(), meta.ino());
        #[cfg(windows)]
        let id = {
            let info = winapi_util::file::information(file)?;
            (info.volume_serial_number(), info.file_index())
        };
        Ok(Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(any(unix, windows))]
            id,
        })
    }

    /// Reopen the current path because a save-by-rename leaves the old handle unchanged.
    pub(crate) fn matches_path(self, path: &Path, root: &Path) -> io::Result<bool> {
        if !plain_metadata(path)?.is_file() || !path.canonicalize()?.starts_with(root) {
            return Ok(false);
        }
        let current = same_file::Handle::from_path(path)?;
        Ok(Self::read(current.as_file())? == self)
    }
}

// Follow the final symlink, including when its target will be created.
fn output_target(dst: &Path) -> io::Result<(PathBuf, Option<File>)> {
    let mut path = dst.to_owned();
    for _ in 0..64 {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => {
                path = path
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(fs::read_link(&path)?);
            }
            Ok(meta) if meta.is_file() => {
                let mut options = File::options();
                options.write(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    const FILE_SHARE_READ: u32 = 1;
                    const FILE_SHARE_DELETE: u32 = 4;
                    // Keep concurrent exports or in-place writes out. A rename-based
                    // save can still proceed; publication rechecks which file is there.
                    options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
                }
                let file = options.open(&path)?;
                return Ok((path, Some(file)));
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "output must be a regular file",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((path, None)),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "too many output symlinks",
    ))
}

pub(crate) fn write_output(
    source: &File,
    destination: &Path,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<u64> {
    let input_alias_error = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "output refers to the input image or source file",
        )
    };
    let (target, existing) = match output_target(destination) {
        Ok(target) => target,
        Err(error) => {
            // A stable reader on Windows denies write access even to its own
            // file. A read-only identity check can still diagnose that alias.
            #[cfg(windows)]
            if error.raw_os_error() == Some(32) // ERROR_SHARING_VIOLATION
                && let Ok(target) = same_file::Handle::from_path(destination)
                && target == same_file::Handle::from_file(source.try_clone()?)?
            {
                return Err(input_alias_error().into());
            }
            return Err(error.into());
        }
    };
    let existing = existing.map(same_file::Handle::from_file).transpose()?;
    if let Some(original) = &existing
        && original == &same_file::Handle::from_file(source.try_clone()?)?
    {
        return Err(input_alias_error().into());
    }
    #[cfg(unix)]
    if let Some(original) = &existing {
        try_write_lock(original.as_file(), "output file is already in use")?;
    }

    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    if existing.is_none() {
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let directory = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut output = builder.prefix(".paladin-").tempfile_in(directory)?;
    write(output.as_file_mut())?;
    output.flush()?;
    let len = output.as_file().metadata()?.len();
    if let Some(original) = existing {
        let metadata = original.as_file().metadata()?;
        let permissions = metadata.permissions();
        #[cfg(unix)]
        let permissions = fs::Permissions::from_mode(permissions.mode() & 0o777);
        output.as_file().set_permissions(permissions)?;
        #[cfg(unix)]
        if !same_inode(&metadata, &fs::symlink_metadata(&target)?) {
            return Err(io::Error::other("output changed during export").into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            // Check the directory entry itself. A new symlink to the original
            // is also a replacement. Identity queries require no data access,
            // including on destinations that permit writing but not reading.
            let current = File::options()
                .access_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&target)?;
            if same_file::Handle::from_file(current)? != original {
                return Err(io::Error::other("output changed during export").into());
            }
            // MoveFileEx cannot replace an open target on all Windows filesystems.
            drop(original);
        }
        output.persist(&target).map_err(|e| e.error)?;
    } else {
        output.persist_noclobber(&target).map_err(|e| e.error)?;
    }
    Ok(len)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::{fs, io, open_image_for_edit, write_output};
    use std::io::Write;

    #[test]
    fn export_holds_the_existing_destination_lock_while_staging() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("output");
        fs::write(&destination, b"previous").unwrap();
        let source = tempfile::tempfile().unwrap();

        write_output(&source, &destination, |out| {
            let busy = open_image_for_edit(&destination).unwrap_err();
            assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
            #[cfg(windows)]
            assert!(fs::File::options().write(true).open(&destination).is_err());
            out.write_all(b"export")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"export");
        open_image_for_edit(&destination).unwrap();
    }

    #[test]
    fn export_preserves_both_files_if_destination_changes_during_staging() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("output");
        let moved = dir.path().join("original");
        fs::write(&destination, b"original contents").unwrap();
        let source = tempfile::tempfile().unwrap();

        let error = write_output(&source, &destination, |out| {
            out.write_all(b"export")?;
            fs::rename(&destination, &moved)?;
            fs::write(&destination, b"replacement contents")?;
            Ok(())
        })
        .unwrap_err();

        assert!(
            error.to_string().contains("output changed during export"),
            "{error}"
        );
        assert_eq!(fs::read(&moved).unwrap(), b"original contents");
        assert_eq!(fs::read(&destination).unwrap(), b"replacement contents");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn export_preserves_destination_created_during_staging() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("output");
        let source = tempfile::tempfile().unwrap();

        let error = write_output(&source, &destination, |out| {
            out.write_all(b"export")?;
            fs::write(&destination, b"created during export")?;
            Ok(())
        })
        .unwrap_err();

        assert!(
            matches!(error, crate::RedSeaError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read(&destination).unwrap(), b"created during export");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn export_preserves_a_mounted_file_moved_to_its_destination() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("output");
        fs::write(&destination, b"previous").unwrap();
        let incoming = dir.path().join("editing.img");
        fs::write(&incoming, b"session data").unwrap();
        let _editor = open_image_for_edit(&incoming).unwrap();
        let source = tempfile::tempfile().unwrap();

        let result = write_output(&source, &destination, |out| {
            out.write_all(b"export")?;
            fs::rename(&incoming, &destination)?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"session data");
    }
}
