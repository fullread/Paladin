//! ISO 9660 Level 1 and Joliet views of a host directory. Both trees refer
//! to the same file extents. File contents are streamed after the metadata.

use crate::host::{FileStamp, plain_metadata};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::BLOCK_SIZE;
use super::descriptor::{Block, descriptor_header, directory_record, volume_descriptor};

const PRIMARY: usize = 0;
const JOLIET: usize = 1;
const ZERO: Block = [0; BLOCK_SIZE as usize];

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[derive(Clone, Copy, Default)]
struct Extent {
    lba: u32,
    size: u32,
}

impl Extent {
    fn reserve(next: &mut u32, size: u32) -> io::Result<Self> {
        let lba = *next;
        *next = lba
            .checked_add(size.div_ceil(BLOCK_SIZE))
            .ok_or_else(|| invalid("image exceeds the ISO 9660 block address limit"))?;
        Ok(Self { lba, size })
    }
}

enum Contents {
    Directory(Vec<usize>),
    File { extent: Extent, stamp: FileStamp },
}

struct Entry {
    path: PathBuf,
    names: [Vec<u8>; 2],
    parent: usize,
    contents: Contents,
}

impl Entry {
    fn is_dir(&self) -> bool {
        matches!(self.contents, Contents::Directory(_))
    }
}

fn joliet_id(name: &str) -> io::Result<Vec<u8>> {
    if name.chars().count() > 64
        || name.chars().any(|c| {
            c <= '\u{1f}' || c as u32 > 0xffff || matches!(c, '*' | '/' | ':' | ';' | '?' | '\\')
        })
    {
        return Err(invalid(format!(
            "name cannot be represented in Joliet (64 UCS-2 characters): {name:?}"
        )));
    }
    Ok(name.encode_utf16().flat_map(u16::to_be_bytes).collect())
}

/// Prefer readable 8.3 aliases. Disambiguate names that fold or truncate
/// alike with a unique numeric stem in this directory.
fn primary_id(
    name: &str,
    is_dir: bool,
    used: &mut HashSet<String>,
    serial: &mut u32,
) -> io::Result<Vec<u8>> {
    fn component(text: &str, limit: usize) -> String {
        text.chars()
            .take(limit)
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect()
    }
    let (stem, ext) = if is_dir {
        (name, "")
    } else {
        name.rsplit_once('.').unwrap_or((name, ""))
    };
    let mut stem = component(stem, 8);
    if stem.is_empty() {
        stem.push('_');
    }
    let ext = component(ext, 3);
    loop {
        let alias = if ext.is_empty() {
            stem.clone()
        } else {
            format!("{stem}.{ext}")
        };
        if used.insert(alias.clone()) {
            return Ok(if is_dir {
                alias
            } else {
                format!("{stem}.{ext};1")
            }
            .into_bytes());
        }
        *serial = serial
            .checked_add(1)
            .ok_or_else(|| invalid("too many colliding ISO names"))?;
        stem = format!("{:08X}", *serial);
    }
}

fn collect(folder: &Path, staging_path: &Path) -> io::Result<Vec<Entry>> {
    if !plain_metadata(folder)?.is_dir() {
        return Err(invalid(format!(
            "expected a source directory: {}",
            folder.display()
        )));
    }
    let mut entries = vec![Entry {
        path: folder.to_path_buf(),
        names: [vec![0], vec![0]],
        parent: 0,
        contents: Contents::Directory(Vec::new()),
    }];
    // Root counts as directory level one in the primary ISO hierarchy.
    let mut dirs = vec![(0, 1, 0)];
    let mut cursor = 0;
    while let Some(&(parent, level, prefix_bytes)) = dirs.get(cursor) {
        cursor += 1;
        let dir = &entries[parent].path;
        plain_metadata(dir)?;
        if !dir.canonicalize()?.starts_with(folder) {
            return Err(invalid(format!(
                "source directory moved outside the selected folder: {}",
                dir.display()
            )));
        }
        let mut children = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
        children.sort_by_key(fs::DirEntry::file_name);
        let mut child_indices = Vec::with_capacity(children.len());
        let mut used = HashSet::new();
        let mut joliet_names = HashSet::new();
        let mut serial = 0;
        for entry in children {
            let path = entry.path();
            if path == staging_path {
                continue;
            }
            let metadata = plain_metadata(&path)?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid(format!("name is not Unicode: {}", path.display())))?;
            let joliet = joliet_id(&name)?;
            if !joliet_names.insert(name.to_uppercase()) {
                return Err(invalid(format!(
                    "case-insensitive Joliet name collision: {}",
                    path.display()
                )));
            }
            // Annex C counts identifier bytes plus the number of containing
            // directories. Count one separator per component, including the
            // leading slash for the root directory.
            let path_bytes = prefix_bytes + 1 + joliet.len();
            if path_bytes > 240 {
                return Err(invalid(format!(
                    "path exceeds the Joliet 240-byte limit: {}",
                    path.display()
                )));
            }
            let id = entries.len();
            let contents = if metadata.is_dir() {
                if level >= 8 || dirs.len() == usize::from(u16::MAX) {
                    return Err(invalid(format!(
                        "ISO 9660 supports 8 directory levels and 65535 directories: {}",
                        path.display()
                    )));
                }
                dirs.push((id, level + 1, path_bytes));
                Contents::Directory(Vec::new())
            } else {
                let stamp = FileStamp::read(same_file::Handle::from_path(&path)?.as_file())?;
                let size = u32::try_from(stamp.size).map_err(|_| {
                    invalid(format!(
                        "file exceeds the single-extent ISO limit (4 GiB minus 1 byte): {}",
                        path.display()
                    ))
                })?;
                Contents::File {
                    extent: Extent { lba: 0, size },
                    stamp,
                }
            };
            entries.push(Entry {
                path,
                names: [
                    primary_id(&name, metadata.is_dir(), &mut used, &mut serial)?,
                    joliet,
                ],
                parent,
                contents,
            });
            child_indices.push(id);
        }
        entries[parent].contents = Contents::Directory(child_indices);
    }
    Ok(entries)
}

struct Directory {
    index: usize,
    parent_number: u16,
    children: Vec<usize>,
}

struct Layout {
    view: usize,
    dirs: Vec<Directory>, // Path-table order: breadth first, then parent, then identifier.
    extents: Vec<Extent>, // Directory index → extent for this namespace.
    tables: [Extent; 2],
}

/// A directory record may end on a sector boundary but must never cross one.
fn record_start(offset: u64, record_len: usize) -> u64 {
    let block = u64::from(BLOCK_SIZE);
    if offset % block + record_len as u64 > block {
        offset.next_multiple_of(block)
    } else {
        offset
    }
}

impl Layout {
    fn plan(view: usize, entries: &[Entry], next: &mut u32) -> io::Result<Self> {
        let mut dirs = vec![Directory {
            index: 0,
            parent_number: 1,
            children: Vec::new(),
        }];
        let mut extents = vec![Extent::default(); entries.len()];
        let mut table_size = 0u32;
        let mut i = 0;
        while i < dirs.len() {
            let index = dirs[i].index;
            let entry = &entries[index];
            let name_len =
                u32::try_from(entry.names[view].len()).expect("ISO identifier length fits");
            table_size += 8 + name_len.next_multiple_of(2); // bounded by 65535 directories
            let Contents::Directory(children) = &entry.contents else {
                unreachable!()
            };
            let mut sorted = children.clone();
            // ECMA-119 compares name and extension before version. Every
            // primary file is version 1; its semicolon would sort incorrectly
            // against a digit in a longer extension such as A.B vs A.B1.
            // Joliet identifiers already sort by UCS-2 big-endian bytes.
            sorted.sort_by_key(|&child| {
                let name = entries[child].names[view].as_slice();
                if view == PRIMARY {
                    name.strip_suffix(b";1").unwrap_or(name)
                } else {
                    name
                }
            });
            let mut length = 68u64; // "." and ".." records, 34 bytes each.
            for &child in &sorted {
                let record_len = (33 + entries[child].names[view].len()).next_multiple_of(2);
                length = record_start(length, record_len) + record_len as u64;
                if entries[child].is_dir() {
                    dirs.push(Directory {
                        index: child,
                        parent_number: u16::try_from(i + 1)
                            .expect("directory count was limited to u16"),
                        children: Vec::new(),
                    });
                }
            }
            dirs[i].children = sorted;
            let size = u32::try_from(length.next_multiple_of(u64::from(BLOCK_SIZE)))
                .map_err(|_| invalid("directory exceeds the ISO 9660 size limit"))?;
            extents[index] = Extent::reserve(next, size)?;
            i += 1;
        }
        let tables = [
            Extent::reserve(next, table_size)?,
            Extent::reserve(next, table_size)?,
        ];
        Ok(Self {
            view,
            dirs,
            extents,
            tables,
        })
    }

    fn descriptor(&self, disc_blocks: u32) -> Block {
        let root = self.extents[0];
        let mut descriptor = volume_descriptor(
            b"PALADIN",
            disc_blocks,
            self.tables[0].size,
            self.tables.map(|t| t.lba),
            root.lba,
            root.size,
        );
        if self.view == JOLIET {
            descriptor[0] = 2;
            descriptor[88..91].copy_from_slice(b"%/E"); // UCS-2, Joliet level 3
            for range in [
                8..40,
                40..72,
                190..318,
                318..446,
                446..574,
                574..702,
                702..739,
                739..776,
                776..813,
            ] {
                let field = &mut descriptor[range.clone()];
                let (pairs, tail) = field.as_chunks_mut::<2>();
                pairs.fill([0, b' ']);
                tail.fill(0);
                if matches!(range.start, 8 | 40 | 574) {
                    for (pair, byte) in pairs.iter_mut().zip(b"PALADIN") {
                        pair[1] = *byte;
                    }
                }
            }
        }
        descriptor
    }

    fn write(&self, output: &mut BufWriter<&mut File>, entries: &[Entry]) -> io::Result<()> {
        for dir in &self.dirs {
            let extent = self.extents[dir.index];
            let parent = self.extents[entries[dir.index].parent];
            let mut offset = 0u64;
            let mut add = |id: &[u8], extent: Extent, flags| -> io::Result<()> {
                let mut buf = [0; 256];
                let len = directory_record(&mut buf, id, extent.lba, extent.size, flags);
                let pos = record_start(offset, len);
                let gap = usize::try_from(pos - offset).expect("gap is less than one sector");
                output.write_all(&ZERO[..gap])?;
                output.write_all(&buf[..len])?;
                offset = pos + len as u64;
                Ok(())
            };
            add(&[0], extent, 2)?;
            add(&[1], parent, 2)?;
            for &child in &dir.children {
                let entry = &entries[child];
                match entry.contents {
                    Contents::File { extent, .. } => add(&entry.names[self.view], extent, 0)?,
                    Contents::Directory(_) => add(&entry.names[self.view], self.extents[child], 2)?,
                }
            }
            let padding = usize::try_from(u64::from(extent.size) - offset)
                .expect("padding is less than one sector");
            output.write_all(&ZERO[..padding])?;
        }
        for little in [true, false] {
            for dir in &self.dirs {
                let id = &entries[dir.index].names[self.view];
                let start = self.extents[dir.index].lba;
                let len = u8::try_from(id.len()).expect("ISO name was limited to 128 bytes");
                output.write_all(&[len, 0])?;
                output.write_all(&if little {
                    start.to_le_bytes()
                } else {
                    start.to_be_bytes()
                })?;
                output.write_all(&if little {
                    dir.parent_number.to_le_bytes()
                } else {
                    dir.parent_number.to_be_bytes()
                })?;
                output.write_all(id)?;
                if !id.len().is_multiple_of(2) {
                    output.write_all(&[0])?;
                }
            }
            write_padding(output, self.tables[0].size)?;
        }
        Ok(())
    }
}

fn write_padding(output: &mut impl Write, used: u32) -> io::Result<()> {
    let count = (BLOCK_SIZE - used % BLOCK_SIZE) % BLOCK_SIZE;
    output.write_all(&ZERO[..count as usize])
}

fn copy_source_file(
    path: &Path,
    folder: &Path,
    stamp: FileStamp,
    staging: &same_file::Handle,
    copy: impl FnOnce(&mut io::Take<&File>) -> io::Result<u64>,
) -> io::Result<()> {
    let changed = || {
        invalid(format!(
            "source file changed while creating the ISO: {}",
            path.display()
        ))
    };
    if !plain_metadata(path)?.is_file() || !path.canonicalize()?.starts_with(folder) {
        return Err(changed());
    }
    let source = same_file::Handle::from_file(File::open(path)?)?;
    if &source == staging || FileStamp::read(source.as_file())? != stamp {
        return Err(changed());
    }
    if copy(&mut source.as_file().take(stamp.size))? != stamp.size
        || !stamp.matches_path(path, folder)?
    {
        return Err(changed());
    }
    Ok(())
}

pub(super) fn write_folder_iso(
    folder: &Path,
    output: &mut File,
    staging_path: &Path,
) -> crate::Result<()> {
    let mut entries = collect(folder, staging_path)?;
    let mut next = 19; // PVD, Joliet SVD, terminator at blocks 16–18.
    let primary = Layout::plan(PRIMARY, &entries, &mut next)?;
    let joliet = Layout::plan(JOLIET, &entries, &mut next)?;
    // Some readers require an in-volume starting block even for a zero-byte
    // file. Give all empty files a single dedicated block.
    let mut empty_lba = None;
    for entry in &mut entries {
        if let Contents::File {
            extent: ref mut file,
            ..
        } = entry.contents
        {
            if file.size == 0 {
                if empty_lba.is_none() {
                    empty_lba = Some(Extent::reserve(&mut next, BLOCK_SIZE)?.lba);
                }
                file.lba = empty_lba.unwrap();
            } else {
                *file = Extent::reserve(&mut next, file.size)?;
            }
        }
    }
    output.set_len(u64::from(next) * u64::from(BLOCK_SIZE))?;
    output.seek(SeekFrom::Start(16 * u64::from(BLOCK_SIZE)))?;
    let staging = same_file::Handle::from_file(output.try_clone()?)?;
    let mut output = BufWriter::new(output);
    output.write_all(&primary.descriptor(next))?;
    output.write_all(&joliet.descriptor(next))?;
    output.write_all(&descriptor_header(255))?;
    primary.write(&mut output, &entries)?;
    joliet.write(&mut output, &entries)?;
    for entry in entries {
        let Contents::File { extent, stamp } = entry.contents else {
            continue;
        };
        copy_source_file(&entry.path, folder, stamp, &staging, |source| {
            io::copy(source, &mut output)
        })?;
        if empty_lba == Some(extent.lba) {
            output.write_all(&ZERO)?;
            empty_lba = None;
        }
        write_padding(&mut output, extent.size)?;
    }
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn replacing_a_source_during_copy_discards_the_standard_iso() {
        let work = tempfile::tempdir().unwrap();
        let folder = work.path().join("project");
        fs::create_dir(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        let path = folder.join("notes.txt");
        let original = b"original ISO payload";
        let replacement = b"modified ISO payload";
        let backup = work.path().join("backup");
        let disc = work.path().join("disc.iso");
        fs::write(&path, original).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let error = super::super::publish_new_image(&disc, |file, staging_path| {
            let entries = collect(&folder, staging_path)?;
            let Contents::File { stamp, .. } = entries[1].contents else {
                panic!("expected the only source file")
            };
            let staging = same_file::Handle::from_file(file.try_clone()?)?;
            copy_source_file(&path, &folder, stamp, &staging, |input| {
                let first = io::copy(&mut input.take(1), file)?;
                fs::rename(&path, &backup)?;
                fs::write(&path, replacement)?;
                File::options()
                    .write(true)
                    .open(&path)?
                    .set_modified(modified)?;
                Ok(first + io::copy(input, file)?)
            })?;
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("source file changed"), "{error}");
        assert!(!disc.exists());
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 2);
        assert_eq!(fs::read(backup).unwrap(), original);
        assert_eq!(fs::read(&path).unwrap(), replacement);
        super::super::create_standard_iso(&folder, &disc).unwrap();
        let image = fs::read(disc).unwrap();
        assert!(
            image
                .windows(replacement.len())
                .any(|bytes| bytes == replacement)
        );
    }

    fn fixture(work: &Path, nested_filename: &str) -> PathBuf {
        let folder = work.join("source");
        fs::create_dir(&folder).unwrap();
        fs::create_dir_all(folder.join("My Folder/Empty")).unwrap();
        fs::write(
            folder.join("My Folder").join(nested_filename),
            b"\x00first\xff",
        )
        .unwrap();
        fs::write(folder.join("My Folder/empty.bin"), []).unwrap();
        // Fill more than one directory block and generate colliding 8.3 aliases.
        for n in 0..80u8 {
            fs::write(folder.join(format!("Archive note {n:02}.txt")), [n]).unwrap();
        }
        folder
    }

    fn make_image(folder: &Path) {
        let folder = folder.canonicalize().unwrap();
        let image = folder.join("disc.iso");
        let mut output = File::create_new(&image).unwrap();
        write_folder_iso(&folder, &mut output, &image).unwrap();
    }

    fn extent_number(bytes: &[u8]) -> u32 {
        let value = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        assert_eq!(value.to_be_bytes(), bytes[4..8]);
        value
    }

    #[test]
    fn both_views_have_complete_directory_and_path_table_records() {
        let work = tempfile::tempdir().unwrap();
        let source = fixture(work.path(), "Café Notes.txt");
        make_image(&source);
        let image = fs::read(source.join("disc.iso")).unwrap();
        let sector = BLOCK_SIZE as usize;
        for (lba, kind) in [(16, 1), (17, 2)] {
            let descriptor = &image[lba * sector..(lba + 1) * sector];
            assert_eq!(descriptor[0], kind);
            assert_eq!(&descriptor[1..6], b"CD001");
            assert_eq!(
                extent_number(&descriptor[80..]) as usize * sector,
                image.len()
            );
            let root = extent_number(&descriptor[158..]) as usize * sector;
            let length = extent_number(&descriptor[166..]) as usize;
            assert!(length > sector);
            let mut seen = HashSet::new();
            // Parse each sector separately. Directory records must never straddle sectors.
            for block in image[root..root + length].chunks_exact(sector) {
                let mut pos = 0;
                while pos < sector && block[pos] != 0 {
                    let record = &block[pos..pos + usize::from(block[pos])];
                    let name = &record[33..33 + usize::from(record[32])];
                    assert!(seen.insert(name.to_vec()), "duplicate identifier {name:?}");
                    if kind == 2 && name == joliet_id("My Folder").unwrap() {
                        let dir = extent_number(&record[2..]) as usize * sector;
                        // Skip the two 34-byte special records. Café sorts first.
                        let first = &image[dir + 68..];
                        let expected = b"\x00C\x00a\x00f\x00\xe9\x00 \x00N\x00o\x00t\x00e\x00s\x00.\x00t\x00x\x00t";
                        assert_eq!(&first[33..33 + usize::from(first[32])], expected);
                        let data = extent_number(&first[2..]) as usize * sector;
                        let data_len = extent_number(&first[10..]) as usize;
                        assert_eq!(&image[data..data + data_len], b"\x00first\xff");
                    }
                    pos += record.len();
                }
            }
            assert_eq!(seen.len(), 83); // ".", "..", one directory and 80 files.
            if kind == 1 {
                assert!(seen.contains(b"MY_FOLDE".as_slice()));
                assert!(seen.contains(b"ARCHIVE_.TXT;1".as_slice()));
            } else {
                assert_eq!(&descriptor[88..91], b"%/E");
                assert!(seen.contains(&joliet_id("Archive note 79.txt").unwrap()));
            }

            // Compare the independent endian copies of all three directory records.
            let length = extent_number(&descriptor[132..]) as usize;
            let little =
                u32::from_le_bytes(descriptor[140..144].try_into().unwrap()) as usize * sector;
            let big =
                u32::from_be_bytes(descriptor[148..152].try_into().unwrap()) as usize * sector;
            let mut pos = 0;
            for parent in [1u16, 1, 2] {
                let l = &image[little + pos..];
                let m = &image[big + pos..];
                let len = usize::from(l[0]);
                assert_eq!(l[0], m[0]);
                assert_eq!(
                    u32::from_le_bytes(l[2..6].try_into().unwrap()),
                    u32::from_be_bytes(m[2..6].try_into().unwrap())
                );
                assert_eq!(l[6..8], parent.to_le_bytes());
                assert_eq!(m[6..8], parent.to_be_bytes());
                assert_eq!(l[8..8 + len], m[8..8 + len]);
                pos += 8 + len.next_multiple_of(2);
            }
            assert_eq!(pos, length);
        }
    }

    #[test]
    fn independent_libarchive_reader_extracts_original_tree_when_available() {
        let Some(reader) = ["bsdtar", "tar"].into_iter().find(|program| {
            Command::new(program)
                .arg("--version")
                .output()
                .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("libarchive"))
        }) else {
            return;
        };
        let work = tempfile::tempdir().unwrap();
        // A libarchive executable may translate filenames through the user's
        // active codepage. The raw-record test covers exact Unicode spelling.
        let source = fixture(work.path(), "Archive Notes.txt");
        make_image(&source);
        let extracted = work.path().join("extracted");
        fs::create_dir(&extracted).unwrap();
        let result = Command::new(reader)
            .current_dir(work.path())
            .args(["-xf", "source/disc.iso", "-C", "extracted"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(extracted.join("My Folder/Empty").is_dir());
        assert_eq!(
            fs::read(extracted.join("My Folder/Archive Notes.txt")).unwrap(),
            b"\x00first\xff"
        );
        assert_eq!(
            fs::metadata(extracted.join("My Folder/empty.bin"))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(fs::read_dir(&extracted).unwrap().count(), 81);
        for n in 0..80u8 {
            assert_eq!(
                fs::read(extracted.join(format!("Archive note {n:02}.txt"))).unwrap(),
                [n]
            );
        }
    }

    #[test]
    fn unsupported_names_and_deep_directories_are_rejected() {
        assert!(joliet_id(&"a".repeat(64)).is_ok());
        for bad in ["a".repeat(65), "x💿".to_owned(), "x;y".to_owned()] {
            assert!(joliet_id(&bad).is_err());
        }
        let work = tempfile::tempdir().unwrap();
        let folder = work.path().canonicalize().unwrap();
        fs::create_dir_all(folder.join("1/2/3/4/5/6/7")).unwrap();
        let stage = folder.join("stage");
        assert!(collect(&folder, &stage).is_ok());
        fs::create_dir(folder.join("1/2/3/4/5/6/7/8")).unwrap();
        assert!(collect(&folder, &stage).is_err());
    }

    #[test]
    fn joliet_path_limit_includes_root_and_directory_separators() {
        let work = tempfile::tempdir().unwrap();
        let folder = work.path().canonicalize().unwrap();
        let dir = folder.join("a".repeat(60));
        fs::create_dir_all(&dir).unwrap();
        let stage = folder.join("stage");
        // /<60 letters>/<59 letters> uses 238 name bytes plus two separators.
        fs::write(dir.join("c".repeat(59)), []).unwrap();
        assert!(collect(&folder, &stage).is_ok());
        fs::write(dir.join("c".repeat(60)), []).unwrap();
        assert!(collect(&folder, &stage).is_err());
    }

    #[test]
    fn primary_extensions_are_ordered_and_empty_files_have_a_real_block() {
        let work = tempfile::tempdir().unwrap();
        for (name, data) in [("A.B", b"".as_slice()), ("A.B1", b"b1"), ("LAST", b"")] {
            fs::write(work.path().join(name), data).unwrap();
        }
        make_image(work.path());
        let image = fs::read(work.path().join("disc.iso")).unwrap();
        let sector = BLOCK_SIZE as usize;
        let descriptor = &image[16 * sector..];
        let root = extent_number(&descriptor[158..]) as usize * sector;
        let mut pos = root + 68;
        let mut empty_blocks = Vec::new();
        for name in [b"A.B;1".as_slice(), b"A.B1;1", b"LAST.;1"] {
            let record = &image[pos..pos + usize::from(image[pos])];
            assert_eq!(&record[33..33 + usize::from(record[32])], name);
            let lba = extent_number(&record[2..]) as usize;
            assert!(lba < image.len() / sector);
            if extent_number(&record[10..]) == 0 {
                empty_blocks.push(lba);
                assert_eq!(image[lba * sector..(lba + 1) * sector], ZERO);
            } else {
                assert_eq!(&image[lba * sector..lba * sector + 2], b"b1");
            }
            pos += record.len();
        }
        assert_eq!(empty_blocks.len(), 2);
        assert_eq!(empty_blocks[0], empty_blocks[1]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_rejected_before_reading_its_target() {
        let work = tempfile::tempdir().unwrap();
        let folder = work.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(folder.join("missing"), folder.join("link")).unwrap();
        let err = collect(&folder, &folder.join("stage")).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
