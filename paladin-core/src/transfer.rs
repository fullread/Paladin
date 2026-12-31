//! Recursive transfers between host folders and mounted RedSea directories.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};

use crate::host::{FileStamp, plain_metadata};
use crate::writer::validate_destination_name;
use crate::{DirEntry, RedSeaError, RedSeaImage, Result, SECTOR_SIZE};

fn invalid(message: impl Into<String>) -> RedSeaError {
    io::Error::new(io::ErrorKind::InvalidInput, message.into()).into()
}

/// Import a host folder into a new directory at the given RedSea path.
/// Files keep their stored bytes, including TempleOS archives. The parent
/// directory must already exist. Import streams the member files into one
/// staged operation and attempts to roll back a failed commit.
///
/// # Errors
/// Reports invalid names, links, special files, existing live destinations,
/// unreadable inputs, insufficient space and image write failures.
pub fn import_folder(
    image: &mut RedSeaImage<impl Read + Write + Seek>,
    host: &Path,
    destination: &str,
) -> Result<()> {
    import_folder_excluding(image, host, destination, &mut |_, _| Ok(false))
}

type SkipHostFile<'a> = dyn FnMut(&Path, &same_file::Handle) -> Result<bool> + 'a;

pub(crate) fn import_folder_excluding(
    image: &mut RedSeaImage<impl Read + Write + Seek>,
    host: &Path,
    destination: &str,
    skip: &mut SkipHostFile<'_>,
) -> Result<()> {
    let (parent, name) = destination.rsplit_once('/').unwrap_or(("", destination));
    let parent = image.resolve_directory_bytes(parent.as_bytes(), |_, _| {})?;
    import_folder_in_filtered(image, host, parent.clus, name.as_bytes(), skip)?;
    Ok(())
}

struct HostEntry {
    path: PathBuf,
    parent: usize,
    name: Vec<u8>,
    file: Option<FileStamp>,
}

fn collect_host(
    root: &Path,
    skip: &mut SkipHostFile<'_>,
    max_sectors: u64,
) -> Result<Vec<HostEntry>> {
    if !plain_metadata(root)?.is_dir() {
        return Err(invalid("select a host folder for import"));
    }
    let mut entries = vec![HostEntry {
        path: root.canonicalize()?,
        parent: 0,
        name: Vec::new(),
        file: None,
    }];
    // Every new directory and even a stored empty file needs a sector.
    // The writer also checks exact allocations and contiguous runs in staging.
    let mut sectors = 1u64;
    let mut i = 0;
    while i < entries.len() {
        if entries[i].file.is_none() {
            let path = &entries[i].path;
            if !plain_metadata(path)?.is_dir()
                || !path.canonicalize()?.starts_with(&entries[0].path)
            {
                return Err(invalid(format!(
                    "source directory changed: {}",
                    path.display()
                )));
            }
            let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            children.sort_by_key(fs::DirEntry::file_name);
            for child in children {
                let path = child.path();
                let meta = plain_metadata(&path)?;
                let file = if meta.is_file() {
                    let handle = same_file::Handle::from_path(&path)?;
                    if skip(&path, &handle)? {
                        continue;
                    }
                    Some(FileStamp::read(handle.as_file())?)
                } else {
                    None
                };
                let name = child.file_name();
                #[cfg(windows)]
                if name.to_str().is_none() {
                    return Err(invalid(format!(
                        "host filename is not valid Unicode: {}",
                        path.display()
                    )));
                }
                let name = name.as_encoded_bytes().to_owned();
                validate_destination_name(&name, meta.is_dir())
                    .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
                let needed = file
                    .map_or(0, |f| f.size)
                    .div_ceil(SECTOR_SIZE as u64)
                    .max(1);
                sectors = sectors
                    .checked_add(needed)
                    .filter(|n| *n <= max_sectors)
                    .ok_or_else(|| {
                        invalid("host folder contents exceed the RedSea volume capacity")
                    })?;
                entries.push(HostEntry {
                    path,
                    parent: i,
                    name,
                    file,
                });
            }
        }
        i += 1;
    }
    Ok(entries)
}

/// Import into a directory identified by cluster and return its cluster after
/// any relocation. Excluded host files (including their hard links) are skipped.
///
/// # Errors
/// See [`import_folder`]. Each excluded path must identify an existing file.
pub fn import_folder_in(
    image: &mut RedSeaImage<impl Read + Write + Seek>,
    host: &Path,
    parent: i64,
    name: &[u8],
    excluded: &[&Path],
) -> Result<i64> {
    let excluded = excluded
        .iter()
        .map(same_file::Handle::from_path)
        .collect::<io::Result<Vec<_>>>()?;
    import_folder_in_filtered(image, host, parent, name, &mut |_, file| {
        Ok(excluded.contains(file))
    })
}

fn import_folder_in_filtered(
    image: &mut RedSeaImage<impl Read + Write + Seek>,
    host: &Path,
    parent: i64,
    name: &[u8],
    skip: &mut SkipHostFile<'_>,
) -> Result<i64> {
    validate_destination_name(name, true)?;
    if image
        .read_dir(parent)?
        .iter()
        .any(|e| !e.attr.is_deleted() && e.name == name)
    {
        return Err(invalid(format!(
            "destination already exists: {}",
            String::from_utf8_lossy(name)
        )));
    }
    let entries = collect_host(host, skip, image.boot().sects.unsigned_abs())?;
    image.with_staged_growth(|img| {
        let (new_parent, imported) = img.mkdir_in_with_parent(parent, name)?;
        let mut clusters = vec![0; entries.len()];
        clusters[0] = imported;
        for (i, entry) in entries.iter().enumerate().skip(1) {
            let current = clusters[entry.parent];
            if let Some(stamp) = entry.file {
                clusters[entry.parent] =
                    with_host_file(&entry.path, &entries[0].path, stamp, skip, |file| {
                        img.add_reader_in_staged(current, &entry.name, file, stamp.size)
                    })?;
            } else {
                let (moved, child) = img.mkdir_in_with_parent(current, &entry.name)?;
                clusters[entry.parent] = moved;
                clusters[i] = child;
            }
        }
        Ok(new_parent)
    })
}

fn with_host_file<T>(
    path: &Path,
    root: &Path,
    stamp: FileStamp,
    skip: &mut SkipHostFile<'_>,
    read: impl FnOnce(&mut File) -> Result<T>,
) -> Result<T> {
    let changed = || {
        invalid(format!(
            "source file changed during import: {}",
            path.display()
        ))
    };
    if !plain_metadata(path)?.is_file() || !path.canonicalize()?.starts_with(root) {
        return Err(changed());
    }
    // Compare the actual open handle to the preflight identity (and exclusions)
    // so replacing a path with a hard link cannot redirect the payload read.
    let mut source = same_file::Handle::from_file(File::open(path)?)?;
    if FileStamp::read(source.as_file())? != stamp || skip(path, &source)? {
        return Err(changed());
    }
    let result = read(source.as_file_mut())?;
    if !stamp.matches_path(path, root)? {
        return Err(changed());
    }
    Ok(result)
}

/// Export a live RedSea directory into a new host directory. The root can be
/// selected with `/`. Deleted entries are skipped and archive bytes are preserved.
///
/// # Errors
/// Reports an existing output, unsafe or conflicting host filenames,
/// malformed directory references and file read/write errors.
pub fn export_folder(
    image: &mut RedSeaImage<impl Read + Seek>,
    source: &str,
    destination: &Path,
) -> Result<()> {
    let dir = image.resolve_directory_bytes(source.as_bytes(), |_, _| {})?;
    export_folder_contents(image, dir.clus, destination)
}

fn host_component(name: &[u8]) -> Result<OsString> {
    #[cfg(unix)]
    let component = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(name.to_vec())
    };
    #[cfg(not(unix))]
    let component = {
        let name = std::str::from_utf8(name).map_err(|_| {
            invalid(format!(
                "filename cannot be represented on this host: {name:?}"
            ))
        })?;
        #[cfg(windows)]
        {
            let stem = name
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end_matches(' ')
                .to_uppercase();
            let reserved = matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || ["COM", "LPT"].iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|s| {
                    matches!(
                        s,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            });
            if reserved
                || name.ends_with(['.', ' '])
                || name.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
            {
                return Err(invalid(format!("invalid Windows filename: {name:?}")));
            }
        }
        OsString::from(name)
    };
    let mut parts = Path::new(&component).components();
    if parts.next() != Some(Component::Normal(OsStr::new(&component))) || parts.next().is_some() {
        return Err(invalid(format!(
            "unsafe host filename: {}",
            component.display()
        )));
    }
    Ok(component)
}

/// Export a live directory identified by cluster to a new host directory.
/// The complete tree is staged in the destination's parent before publication.
///
/// # Errors
/// See [`export_folder`].
pub fn export_folder_at(
    image: &mut RedSeaImage<impl Read + Seek>,
    cluster: i64,
    destination: &Path,
) -> Result<()> {
    image.live_directory_path(cluster)?;
    export_folder_contents(image, cluster, destination)
}

fn export_folder_contents(
    image: &mut RedSeaImage<impl Read + Seek>,
    cluster: i64,
    destination: &Path,
) -> Result<()> {
    if destination.file_name().is_none() {
        return Err(invalid("choose a new destination folder name"));
    }
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            return Err(invalid(format!(
                "destination already exists: {}",
                destination.display()
            )));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::Builder::new()
        .prefix(".paladin-export-")
        .tempdir_in(parent)?;
    let root = stage.path().join("contents");
    fs::create_dir(&root)?;
    let mut dirs = vec![(cluster, root.clone())];
    let mut seen = HashSet::from([cluster]);
    let mut files = Vec::new();
    // Creating exclusively inside the private stage checks actual host name
    // equivalence (including case and normalization) before reading payloads.
    while let Some((clus, path)) = dirs.pop() {
        for entry in image.read_dir(clus)? {
            if entry.attr.is_deleted() || matches!(entry.name.as_slice(), b"." | b"..") {
                continue;
            }
            let child = path.join(host_component(&entry.name)?);
            if entry.attr.is_dir() {
                if !seen.insert(entry.clus) {
                    return Err(invalid("repeated directory cluster in export tree"));
                }
                fs::create_dir(&child).map_err(|e| invalid(format!("{}: {e}", child.display())))?;
                dirs.push((entry.clus, child));
            } else {
                File::create_new(&child)
                    .map_err(|e| invalid(format!("{}: {e}", child.display())))?;
                files.push((entry, child));
            }
        }
    }
    for (entry, path) in files {
        write_stored_file(image, &entry, &path)?;
    }
    // The enclosing TempDir owns cleanup, including any nonempty staging
    // tree if the no-replace rename loses a race with another exporter.
    publish_folder(&root, destination)?;
    Ok(())
}

fn publish_folder(root: &Path, destination: &Path) -> io::Result<()> {
    match tempfile::TempPath::try_from_path(root)?.persist_noclobber(destination) {
        Ok(()) => Ok(()),
        #[cfg(unix)]
        Err(e) if e.error.kind() != io::ErrorKind::AlreadyExists => {
            // tempfile uses a directory-capable no-replace rename on current
            // Linux and macOS. On older filesystems and BSD its hard-link
            // fallback cannot link directories.
            publish_to_new_reservation(root, destination)
        }
        Err(e) => Err(e.error),
    }
}

#[cfg(unix)]
fn publish_to_new_reservation(root: &Path, destination: &Path) -> io::Result<()> {
    // Reserve a fresh empty name exclusively, then use POSIX rename over
    // our own reservation. Competing exporters never replace each other.
    fs::create_dir(destination)?;
    if let Err(error) = fs::rename(root, destination) {
        // A plain rmdir leaves any contents added by another caller intact.
        let _ = fs::remove_dir(destination);
        return Err(error);
    }
    Ok(())
}

fn write_stored_file(
    image: &mut RedSeaImage<impl Read + Seek>,
    entry: &DirEntry,
    path: &Path,
) -> Result<()> {
    let size =
        u64::try_from(entry.size).map_err(|_| invalid("negative file size in export tree"))?;
    let mut output = File::options().write(true).open(path)?;
    let mut offset = 0;
    while offset < size {
        let bytes = image.read_file_range(entry, offset, 1024 * 1024)?;
        output.write_all(&bytes)?;
        offset += bytes.len() as u64;
    }
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_an_open_project_file_discards_the_staged_import() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir(&root).unwrap();
        let path = root.join("Notes");
        let backup = temp.path().join("backup");
        fs::write(&path, b"original").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut disk = io::Cursor::new(vec![0; 32 * SECTOR_SIZE]);
        crate::RedSeaFormatter::format(&mut disk, 32, 0, 0).unwrap();
        let before = disk.get_ref().clone();
        let mut image = RedSeaImage::mount(disk, 0).unwrap();
        let mut visits = 0;
        let error = import_folder_excluding(&mut image, &root, "/Project", &mut |_, _| {
            visits += 1;
            // The second callback runs after the preflight stamp matched the opened reader.
            if visits == 2 {
                fs::rename(&path, &backup)?;
                fs::write(&path, b"modified")?;
                File::options()
                    .write(true)
                    .open(&path)?
                    .set_modified(modified)?;
            }
            Ok(false)
        })
        .unwrap_err();
        assert_eq!(visits, 2);
        assert!(
            error
                .to_string()
                .contains("source file changed during import"),
            "{error}"
        );
        assert_eq!(image.inspection_source().0.get_ref(), &before);
        assert_eq!(fs::read(backup).unwrap(), b"original");
        import_folder(&mut image, &root, "/Project").unwrap();
        assert_eq!(image.open("/Project/Notes").unwrap(), b"modified");
    }

    #[test]
    fn replaced_input_cannot_redirect_the_staged_read() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("input");
        let sensitive = root.join("mounted.iso");
        fs::write(&path, b"ordinary").unwrap();
        fs::write(&sensitive, b"excluded").unwrap();
        let stamp = FileStamp::read(&File::open(&path).unwrap()).unwrap();
        let excluded = same_file::Handle::from_path(&sensitive).unwrap();
        fs::remove_file(&path).unwrap();
        fs::hard_link(sensitive, &path).unwrap();
        assert!(
            with_host_file(
                &path,
                &root,
                stamp,
                &mut |_, file| Ok(file == &excluded),
                |_| -> Result<()> { panic!("excluded file contents must not be read") }
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_publication_on_a_filesystem_without_no_replace_rename() {
        let temp = tempfile::tempdir().unwrap();
        let staged = temp.path().join("staged");
        let destination = temp.path().join("finished");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("hello"), b"complete").unwrap();
        publish_to_new_reservation(&staged, &destination).unwrap();
        assert_eq!(fs::read(destination.join("hello")).unwrap(), b"complete");
        fs::create_dir(&staged).unwrap();
        assert_eq!(
            publish_to_new_reservation(&staged, &destination)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}
