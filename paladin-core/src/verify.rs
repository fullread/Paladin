//! Read-only allocation accounting and consistency checks for a selected RedSea volume.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use serde::Serialize;

use crate::{BootSector, DIR_ENTRY_SIZE, DirEntry, RedSeaImage, Result, SECTOR_SIZE};

mod allocation_map;
pub use allocation_map::{AllocationMap, AllocationRegion, space_usage};

/// Space available to ordinary entries according to the RedSea allocation bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SpaceUsage {
    /// Size of the selected volume, including its metadata.
    pub capacity_bytes: u64,
    /// Total bytes in data sectors marked free in the bitmap.
    pub free_bytes: u64,
    /// Byte length of the longest run of data sectors marked free at scan time.
    pub largest_free_extent_bytes: u64,
}

fn bit(bitmap: &[u8], boot: BootSector, cluster: i64) -> bool {
    // BootSector::parse verifies the bitmap can cover this range. Terry counts
    // from the last bitmap sector (bit 0); ordinary allocations begin at bit 1.
    let index = (cluster - (boot.data_area() - 1)).unsigned_abs();
    bitmap[usize::try_from(index / 8).expect("index within the in-memory bitmap")]
        & (1 << (index % 8))
        != 0
}

/// A defect found during read-only verification.
#[derive(Debug, Serialize)]
pub struct VerifyIssue {
    /// Stable machine-readable category.
    pub code: &'static str,
    /// Display path of the affected live entry, when there is one.
    pub path: Option<String>,
    /// Original absolute path bytes, including slash separators.
    pub path_bytes: Option<Vec<u8>>,
    /// First affected absolute sector, when applicable.
    pub cluster: Option<i64>,
    /// Human-readable description.
    pub message: String,
}

/// Result of walking reachable directories and comparing their allocations with the bitmap.
#[derive(Debug, Default, Serialize)]
pub struct VerifyReport {
    /// True when the scan completed without finding a defect.
    pub ok: bool,
    /// Count of reachable live file records, including empty files.
    pub files_checked: u64,
    /// Count of distinct directories visited, including the root.
    pub directories_checked: u64,
    /// Whether the selected volume belonged to a native El Torito disc.
    pub boot_checked: bool,
    /// Allocated data bytes outside all reachable live extents. This includes
    /// storage retained by soft deletion. Null when ownership could not be fully checked.
    pub unreferenced_allocated_bytes: Option<u64>,
    /// Total defects detected; adjacent bitmap discrepancies are grouped.
    pub issue_count: u64,
    /// The first 256 diagnostics. The total is always available in `issue_count`.
    pub issues: Vec<VerifyIssue>,
}

impl VerifyReport {
    /// A one-line count of files, directories and issues for the CLI and desktop app.
    #[must_use]
    pub fn summary(&self) -> String {
        let files = self.files_checked;
        let dirs = self.directories_checked;
        let issues = self.issue_count;
        let file = if files == 1 { "file" } else { "files" };
        let dir = if dirs == 1 {
            "directory"
        } else {
            "directories"
        };
        let issue = if issues == 1 { "issue" } else { "issues" };
        format!("{files} {file}, {dirs} {dir}, {issues} {issue}")
    }

    fn check_directory_self(&mut self, path: &[u8], cluster: i64, own: &DirEntry) {
        if own.clus != cluster {
            self.issue(
                "directory_self",
                Some(path),
                Some(cluster),
                format!("Self record points to sector {}", own.clus),
            );
        }
        if own.size <= 0 || !own.size.unsigned_abs().is_multiple_of(SECTOR_SIZE as u64) {
            self.issue(
                "invalid_directory_capacity",
                Some(path),
                Some(cluster),
                format!(
                    "Directory at sector {cluster} declares {} bytes. Expected a positive multiple of {SECTOR_SIZE} bytes.",
                    own.size
                ),
            );
        }
    }

    fn check_directory_records(
        &mut self,
        path: &[u8],
        cluster: i64,
        size: i64,
        is_root: bool,
        records: DirectoryRecords,
    ) {
        if !is_root && !records.has_parent {
            self.issue(
                "invalid_directory_parent",
                Some(path),
                Some(cluster),
                "Expected a live '..' directory record in slot 1".into(),
            );
        }
        if !records.has_terminator {
            self.issue(
                "missing_directory_terminator",
                Some(path),
                Some(cluster),
                format!("No zero-name terminator within the directory's {size} bytes"),
            );
        }
    }

    fn check_directory_size(
        &mut self,
        path: &[u8],
        cluster: i64,
        parent_size: Option<i64>,
        self_size: Option<i64>,
    ) {
        if let (Some(parent_size), Some(self_size)) = (parent_size, self_size)
            && parent_size != self_size
        {
            self.issue(
                "directory_size_mismatch",
                Some(path),
                Some(cluster),
                format!(
                    "Parent entry size {parent_size} bytes, self-record size {self_size} bytes"
                ),
            );
        }
    }

    fn issue(
        &mut self,
        code: &'static str,
        path: Option<&[u8]>,
        cluster: Option<i64>,
        message: String,
    ) {
        self.issue_count += 1;
        if self.issues.len() < 256 {
            self.issues.push(VerifyIssue {
                code,
                path: path.map(|s| String::from_utf8_lossy(s).into_owned()),
                path_bytes: path.map(<[u8]>::to_vec),
                cluster,
                message,
            });
        }
    }
}

struct Extent {
    start: i64,
    end: i64,
    path: Vec<u8>,
}

fn extent(
    report: &mut VerifyReport,
    boot: BootSector,
    cluster: i64,
    size: i64,
    path: &[u8],
) -> Option<Extent> {
    let sectors = size / 512 + i64::from(size % 512 != 0);
    if size < 0
        || cluster < boot.data_area()
        || cluster >= boot.volume_end()
        || sectors.max(1) > boot.volume_end() - cluster
    {
        report.issue(
            "invalid_extent",
            Some(path),
            Some(cluster),
            format!("Invalid extent for {size} bytes at sector {cluster}"),
        );
        return None;
    }
    Some(Extent {
        start: cluster,
        end: cluster + sectors.max(1),
        path: path.to_vec(),
    })
}

#[derive(Clone, Copy, Default)]
struct DirectoryRecords {
    has_parent: bool,
    has_terminator: bool,
}

// The self record covers the allocated directory, including unused tail sectors.
// Read in bounded chunks and stop as soon as the native terminator appears.
fn directory_entries<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    mut cluster: i64,
    mut remaining: u64,
    mut chunk: Vec<u8>,
    mut visit: impl FnMut(u64, DirEntry),
) -> Result<DirectoryRecords> {
    let mut records = DirectoryRecords::default();
    let mut skip = 1;
    let mut slot = 1;
    while remaining > 0 {
        let size = usize::try_from(remaining.min(chunk.len() as u64)).expect("at most one chunk");
        let (entries, _) = chunk[..size].as_chunks::<DIR_ENTRY_SIZE>();
        for record in entries.iter().skip(skip) {
            if DirEntry::is_terminator(record) {
                records.has_terminator = true;
                return Ok(records);
            }
            let entry = DirEntry::parse(record)?;
            if slot == 1 {
                records.has_parent =
                    entry.name == b".." && entry.attr.is_dir() && !entry.attr.is_deleted();
            }
            visit(slot, entry);
            slot += 1;
        }
        remaining -= size as u64;
        if remaining != 0 {
            cluster += i64::try_from(chunk.len() / SECTOR_SIZE).expect("at most 64 sectors");
            let count = usize::try_from(remaining.div_ceil(512).min(64)).unwrap();
            chunk = image.read_sectors(cluster, count)?;
        }
        skip = 0;
    }
    Ok(records)
}

// Skip tombstones and structural links. A native child's '..' may still point
// to its parent's old extent after a relocation; only forward links own storage.
fn walk<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    report: &mut VerifyReport,
) -> (Vec<Extent>, bool) {
    let boot = *image.boot();
    let mut extents = Vec::new();
    let mut complete = true;
    let mut dirs = vec![(boot.root_clus, b"/".to_vec(), None)];
    let mut seen = HashMap::new();
    while let Some((dir, path, parent_size)) = dirs.pop() {
        if let Some((first, self_size)) = seen.get(&dir) {
            report.issue(
                "repeated_directory",
                Some(&path),
                Some(dir),
                format!("Directory already referenced by {first} (cycle or multiple parents)"),
            );
            report.check_directory_size(&path, dir, parent_size, *self_size);
            continue;
        }
        let mut self_size = None;
        report.directories_checked += 1;
        let contents = (|| -> Result<()> {
            let first = image.read_sectors(dir, 1)?;
            let own = DirEntry::parse(&first)?;
            if own.name.is_empty() || !own.attr.is_dir() || own.attr.is_deleted() {
                return Err(crate::RedSeaError::InvariantViolation {
                    message: "invalid directory self record".into(),
                });
            }
            self_size = Some(own.size);
            report.check_directory_size(&path, dir, parent_size, self_size);
            report.check_directory_self(&path, dir, &own);
            if dir == boot.root_clus && own.name != b"." {
                report.issue(
                    "directory_self",
                    Some(&path),
                    Some(dir),
                    format!(
                        "Expected root self-record name '.', found {:?}",
                        own.name_str()
                    ),
                );
            }
            let Some(allocation) = extent(report, boot, dir, own.size, &path) else {
                complete = false;
                return Ok(());
            };
            extents.push(allocation);
            let mut first_slots = HashMap::new();
            let capacity = own.size.unsigned_abs();
            let records = directory_entries(image, dir, capacity, first, |slot, entry| {
                if entry.attr.is_deleted() || matches!(entry.name.as_slice(), b"." | b"..") {
                    return;
                }
                let mut child = path.clone();
                if child.len() > 1 {
                    child.push(b'/');
                }
                child.extend_from_slice(&entry.name);
                let first_slot = *first_slots.entry(entry.name).or_insert(slot);
                if first_slot != slot {
                    report.issue(
                        "duplicate_name",
                        Some(&child),
                        Some(dir),
                        format!("Duplicate live name in directory slots {first_slot} and {slot}"),
                    );
                }
                if entry.attr.is_dir() {
                    dirs.push((entry.clus, child, Some(entry.size)));
                } else {
                    report.files_checked += 1;
                    // Native empty files can use -1 or 0. A Paladin-created empty file owns one sector.
                    if entry.size == 0 && matches!(entry.clus, -1 | 0) {
                        return;
                    }
                    if let Some(allocation) = extent(report, boot, entry.clus, entry.size, &child) {
                        extents.push(allocation);
                    } else {
                        complete = false;
                    }
                }
            })?;
            report.check_directory_records(&path, dir, own.size, dir == boot.root_clus, records);
            Ok(())
        })();
        seen.insert(
            dir,
            (String::from_utf8_lossy(&path).into_owned(), self_size),
        );
        if let Err(error) = contents {
            complete = false;
            report.issue(
                "unreadable_directory",
                Some(&path),
                Some(dir),
                error.to_string(),
            );
        }
    }
    (extents, complete)
}

// The sorted, disjoint portions of extents and gaps partition the data area.
// Visiting every bitmap bit once also handles allocations crossing bytes or bitmap sectors.
fn check_range(
    report: &mut VerifyReport,
    bitmap: &[u8],
    boot: BootSector,
    start: i64,
    end: i64,
    owner: Option<&[u8]>,
) {
    let mut cluster = start;
    while cluster < end {
        if bit(bitmap, boot, cluster) == owner.is_some() {
            cluster += 1;
            continue;
        }
        let first = cluster;
        while cluster < end && bit(bitmap, boot, cluster) != owner.is_some() {
            cluster += 1;
        }
        let sectors = (cluster - first).unsigned_abs();
        if owner.is_some() {
            report.issue(
                "live_marked_free",
                owner,
                Some(first),
                format!("Live allocation marked free, {sectors} sectors starting at {first}"),
            );
        } else if let Some(bytes) = &mut report.unreferenced_allocated_bytes {
            *bytes += sectors * 512;
        }
    }
}

fn compare_allocations(
    report: &mut VerifyReport,
    boot: BootSector,
    bitmap: &[u8],
    extents: &mut [Extent],
    complete: bool,
) {
    report.unreferenced_allocated_bytes = complete.then_some(0);
    if bitmap[0] & 1 == 0 {
        report.issue(
            "reserved_marked_free",
            None,
            Some(boot.data_area() - 1),
            "The last bitmap sector is marked free".into(),
        );
    }
    extents.sort_by_key(|extent| extent.start);
    let mut cursor = boot.data_area();
    let mut previous: &[u8] = b"/";
    for entry in extents.iter() {
        if entry.start < cursor {
            report.issue(
                "overlapping_extents",
                Some(&entry.path),
                Some(entry.start),
                format!("Allocation overlaps {}", String::from_utf8_lossy(previous)),
            );
        } else if complete {
            check_range(report, bitmap, boot, cursor, entry.start, None);
        }
        if entry.end > cursor {
            check_range(
                report,
                bitmap,
                boot,
                cursor.max(entry.start),
                entry.end,
                Some(&entry.path),
            );
            previous = &entry.path;
            cursor = entry.end;
        }
    }
    if complete {
        check_range(report, bitmap, boot, cursor, boot.volume_end(), None);
    }
}

/// Check live RedSea allocations, directory references, and sibling name uniqueness.
/// For a native bootable TempleOS ISO, also check the optical descriptors, boot catalog
/// and kernel locator.
/// The caller should keep the backing bytes stable for the duration of the scan.
pub fn verify_volume<R: Read + Seek>(image: &mut RedSeaImage<R>) -> VerifyReport {
    let mut report = VerifyReport::default();
    let boot = *image.boot();
    let (source, offset) = image.inspection_source();
    match source.seek(SeekFrom::End(0)) {
        Ok(length) if boot.sects.unsigned_abs() > length.saturating_sub(offset) / 512 => {
            report.issue(
                "short_volume",
                None,
                None,
                "The declared volume extends beyond the backing image".into(),
            );
        }
        Err(e) => report.issue("image_length", None, None, e.to_string()),
        _ => {}
    }
    let (mut extents, complete) = walk(image, &mut report);
    match image.read_bitmap() {
        Ok(bitmap) => compare_allocations(&mut report, boot, &bitmap, &mut extents, complete),
        Err(e) => report.issue(
            "unreadable_bitmap",
            None,
            Some(boot.drv_offset + 1),
            e.to_string(),
        ),
    }
    let (source, offset) = image.inspection_source();
    match crate::iso::verify_native_boot_if_present(source, offset) {
        Ok(boot) => report.boot_checked = !matches!(boot, crate::iso::NativeBoot::Absent),
        Err(e) => {
            report.boot_checked = true;
            report.issue(
                "boot_record",
                Some(b"/0000Boot/0000Kernel.BIN.C"),
                None,
                e.to_string(),
            );
        }
    }
    report.ok = report.issue_count == 0;
    report
}

mod boot;
pub use boot::{BootStatus, boot_status};
