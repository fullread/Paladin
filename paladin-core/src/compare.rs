//! Read-only comparison of a live RedSea folder and a host folder.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

use crate::host::plain_metadata;
use crate::walk::read_children;
use crate::{DirEntry, EntryVisibility, RedSeaError, RedSeaImage, Result};

/// How a relative path differs between the two folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DifferenceKind {
    /// Only the live image tree contains the entry.
    OnlyInImage,
    /// Only the host tree contains the entry.
    OnlyOnHost,
    /// Two regular files differ in length or stored contents.
    DifferentBytes,
    /// One entry is a directory and the other is a file.
    TypeMismatch,
}

/// A difference at a path relative to the selected folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// Case-sensitive filename bytes, joined by '/' with no leading separator.
    pub path: Vec<u8>,
    /// What differs at this path.
    pub kind: DifferenceKind,
}

struct Folder {
    path: Vec<u8>,
    image: Option<i64>,
    host: Option<PathBuf>,
}

#[derive(Default)]
struct Child {
    image: Option<DirEntry>,
    host: Option<PathBuf>,
}

fn child_path(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = parent.to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

fn host_error(path: &Path, err: &io::Error) -> RedSeaError {
    io::Error::new(err.kind(), format!("{}: {err}", path.display())).into()
}

fn image_error(path: &[u8], err: impl std::fmt::Display) -> RedSeaError {
    let location = if path.is_empty() {
        "selected image folder".into()
    } else {
        format!("image entry ./{}", String::from_utf8_lossy(path))
    };
    io::Error::other(format!("{location}: {err}")).into()
}

impl Folder {
    fn children(
        &self,
        image: &mut RedSeaImage<impl Read + Seek>,
        host_root: &Path,
        check: &mut impl FnMut() -> Result<()>,
    ) -> Result<HashMap<Vec<u8>, Child>> {
        let mut children = HashMap::<Vec<u8>, Child>::new();
        if let Some(cluster) = self.image {
            let entries = read_children(image, cluster, EntryVisibility::LiveOnly)
                .map_err(|e| image_error(&self.path, e))?;
            for entry in entries {
                check()?;
                if entry.name.contains(&b'/') {
                    return Err(image_error(
                        &self.path,
                        "entry name contains a path separator",
                    ));
                }
                let child = children.entry(entry.name.clone()).or_default();
                if child.image.is_some() {
                    return Err(image_error(
                        &child_path(&self.path, &entry.name),
                        "duplicate live name",
                    ));
                }
                child.image = Some(entry);
            }
        }
        if let Some(path) = &self.host {
            let actual = path.canonicalize().map_err(|e| host_error(path, &e))?;
            if !actual.starts_with(host_root)
                || !plain_metadata(path)
                    .map_err(|e| host_error(path, &e))?
                    .is_dir()
            {
                return Err(host_error(
                    path,
                    &io::Error::other("expected a directory inside the selected host folder"),
                ));
            }
            for entry in fs::read_dir(path).map_err(|e| host_error(path, &e))? {
                check()?;
                let entry = entry.map_err(|e| host_error(path, &e))?;
                let name = entry.file_name().as_encoded_bytes().to_vec();
                children.entry(name).or_default().host = Some(entry.path());
            }
        }
        Ok(children)
    }
}

/// Compare live descendants by exact name, entry type and stored file bytes.
/// The two folder names, timestamps and other attributes do not affect equality.
/// Results are sorted by relative path. A one-sided folder contributes both its
/// own path and all descendants, including below a file/folder mismatch.
///
/// # Errors
/// Returns an error for unreadable directories or matched files, unsupported host
/// links or special files, or ambiguous image paths. A false `keep_going` result
/// interrupts the comparison without returning partial results.
pub fn compare_folder(
    image: &mut RedSeaImage<impl Read + Seek>,
    image_folder: i64,
    host_folder: &Path,
    mut keep_going: impl FnMut() -> bool,
) -> Result<Vec<Difference>> {
    let mut check = || -> Result<()> {
        if keep_going() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::Interrupted, "folder comparison cancelled").into())
        }
    };
    check()?;
    image.live_directory_path_while(image_folder, &mut check)?;
    if !plain_metadata(host_folder)
        .map_err(|e| host_error(host_folder, &e))?
        .is_dir()
    {
        return Err(host_error(
            host_folder,
            &io::Error::other("select a host folder"),
        ));
    }
    let root = host_folder
        .canonicalize()
        .map_err(|e| host_error(host_folder, &e))?;
    let mut pending = vec![Folder {
        path: Vec::new(),
        image: Some(image_folder),
        host: Some(root.clone()),
    }];
    let mut visited = HashSet::from([image_folder]);
    let mut differences = Vec::new();
    // Reuse the host buffer even when a folder has many small files.
    let mut buffer = vec![0; 128 * 1024];
    while let Some(folder) = pending.pop() {
        check()?;
        for (name, child) in folder.children(image, &root, &mut check)? {
            check()?;
            let path = child_path(&folder.path, &name);
            let meta = child
                .host
                .as_ref()
                .map(|p| plain_metadata(p).map_err(|e| host_error(p, &e)))
                .transpose()?;
            let image_dir = child
                .image
                .as_ref()
                .filter(|e| e.attr.is_dir())
                .map(|e| e.clus);
            let host_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
            let kind = match (&child.image, &child.host) {
                (None, _) => Some(DifferenceKind::OnlyOnHost),
                (_, None) => Some(DifferenceKind::OnlyInImage),
                (Some(_), Some(_)) if image_dir.is_some() != host_dir => {
                    Some(DifferenceKind::TypeMismatch)
                }
                (Some(entry), Some(host)) if !host_dir => {
                    let equal = files_equal(image, entry, host, &path, &mut buffer, &mut check)?;
                    (!equal).then_some(DifferenceKind::DifferentBytes)
                }
                _ => None,
            };
            if let Some(kind) = kind {
                differences.push(Difference {
                    path: path.clone(),
                    kind,
                });
            }
            if let Some(cluster) = image_dir
                && !visited.insert(cluster)
            {
                return Err(image_error(
                    &path,
                    format!("repeated directory cluster {cluster}"),
                ));
            }
            if image_dir.is_some() || host_dir {
                pending.push(Folder {
                    path,
                    image: image_dir,
                    host: child.host.filter(|_| host_dir),
                });
            }
        }
    }
    differences.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(differences)
}

fn files_equal(
    image: &mut RedSeaImage<impl Read + Seek>,
    entry: &DirEntry,
    host: &Path,
    relative: &[u8],
    buffer: &mut [u8],
    check: &mut impl FnMut() -> Result<()>,
) -> Result<bool> {
    let size =
        u64::try_from(entry.size).map_err(|_| image_error(relative, "negative file size"))?;
    let mut file = File::open(host).map_err(|e| host_error(host, &e))?;
    let before = file.metadata().map_err(|e| host_error(host, &e))?;
    if !before.is_file() {
        return Err(host_error(
            host,
            &io::Error::other("expected a regular file"),
        ));
    }
    let mut equal = before.len() == size;
    let mut offset = 0;
    while equal && offset < size {
        check()?;
        let bytes = image
            .read_file_range(entry, offset, buffer.len() as u64)
            .map_err(|e| image_error(relative, e))?;
        let host_bytes = &mut buffer[..bytes.len()];
        file.read_exact(host_bytes)
            .map_err(|e| host_error(host, &e))?;
        equal = host_bytes == bytes;
        offset += bytes.len() as u64;
    }
    // Editors that save by rename can replace the path while this handle still
    // holds all the original bytes and timestamps.
    let after = plain_metadata(host).map_err(|e| host_error(host, &e))?;
    let opened = same_file::Handle::from_file(file).map_err(|e| host_error(host, &e))?;
    let current = same_file::Handle::from_path(host).map_err(|e| host_error(host, &e))?;
    if opened != current
        || before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
    {
        return Err(host_error(
            host,
            &io::Error::other("file changed during comparison"),
        ));
    }
    Ok(equal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RedSeaFormatter, SECTOR_SIZE};
    use std::io::Cursor;

    #[test]
    fn comparison_detects_a_host_file_replaced_between_chunks() {
        let temp = tempfile::tempdir().unwrap();
        let host = temp.path().join("Note");
        let moved = temp.path().join("original");
        let original = b"abcdefgh";
        let replacement = b"ABCDEFGH";
        fs::write(&host, original).unwrap();
        let modified = fs::metadata(&host).unwrap().modified().unwrap();
        let mut disk = Cursor::new(vec![0; 8 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut disk, 8, 0, 0).unwrap();
        let mut image = RedSeaImage::mount(disk, 0).unwrap();
        image.add_file(b"Note", original).unwrap();
        let entry = image.stat("/Note").unwrap();
        let mut chunk = 0;
        let result = files_equal(&mut image, &entry, &host, b"Note", &mut [0; 4], &mut || {
            chunk += 1;
            if chunk == 2 {
                fs::rename(&host, &moved)?;
                fs::write(&host, replacement)?;
                File::options()
                    .write(true)
                    .open(&host)?
                    .set_modified(modified)?;
            }
            Ok(())
        });
        let error = result.unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("Note") && message.contains("changed during comparison"),
            "{message}"
        );
        assert_eq!(fs::read(&moved).unwrap(), original);
        assert_eq!(fs::read(&host).unwrap(), replacement);
        assert_eq!(fs::metadata(host).unwrap().modified().unwrap(), modified);
    }
}
