//! Check proposed writes against storage owned by live directory records.

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Seek};
use std::ops::Range;

use super::{DIR_ENTRY_SIZE, DirEntry, RedSeaError, RedSeaImage, Result, SECTOR_SIZE};

enum Owner {
    Directory(i64),
    File { parent: i64, index: usize },
}

fn invalid(message: &str) -> RedSeaError {
    RedSeaError::InvariantViolation {
        message: message.into(),
    }
}

/// Existing sectors that a directory operation will rewrite or release.
pub(super) struct DirectoryWrite {
    owner: i64,
    sectors: Range<i64>,
}

impl DirectoryWrite {
    pub(super) fn new(owner: i64, start: i64, count: i64) -> Result<Self> {
        let end = start
            .checked_add(count)
            .ok_or_else(|| invalid("directory write extent overflow"))?;
        Ok(Self {
            owner,
            sectors: start..end,
        })
    }
}

fn allocated_extent(clus: i64, size: i64) -> Result<Range<i64>> {
    let bytes = u64::try_from(size).map_err(|_| invalid("negative size in a live entry"))?;
    let sectors = i64::try_from(bytes.div_ceil(SECTOR_SIZE as u64).max(1))
        .map_err(|_| invalid("extent exceeds the supported size"))?;
    let end = clus
        .checked_add(sectors)
        .ok_or_else(|| invalid("extent overflow"))?;
    Ok(clus..end)
}

pub(super) fn file_extent(entry: &DirEntry) -> Result<Range<i64>> {
    // Native zero-length records can use -1 (whole-file write) or 0 (open then close).
    // Paladin treats an empty file with a real cluster as owning its first sector.
    if entry.size == 0 && matches!(entry.clus, -1 | 0) {
        return Ok(0..0);
    }
    allocated_extent(entry.clus, entry.size)
}

impl<R: Read + Seek> RedSeaImage<R> {
    /// Moving an entry rewrites its old record and may update a directory's self-name or parent link.
    pub(super) fn check_move_source(
        &mut self,
        parent: i64,
        sector: i64,
        entry: &DirEntry,
    ) -> Result<()> {
        let source = DirectoryWrite::new(parent, sector, 1)?;
        if entry.attr.is_dir() {
            self.check_allocation_ownership(
                &[],
                &mut [source, DirectoryWrite::new(entry.clus, entry.clus, 1)?],
            )
        } else {
            self.check_allocation_ownership(&[], &mut [source])
        }
    }

    /// Both the new entry and the following end marker belong to the append.
    pub(super) fn check_append_ownership(
        &mut self,
        parent: i64,
        sector: i64,
        offset: usize,
        allocations: &[Range<i64>],
    ) -> Result<()> {
        let count = if offset + DIR_ENTRY_SIZE == SECTOR_SIZE {
            2
        } else {
            1
        };
        self.check_allocation_ownership(
            allocations,
            &mut [DirectoryWrite::new(parent, sector, count)?],
        )
    }

    /// Check a first-fit allocation or a batch of disjoint allocations ordered
    /// by start sector. Any directory sectors being rewritten or released must
    /// belong exclusively to their specified live directories. Check both in one walk.
    pub(super) fn check_allocation_ownership(
        &mut self,
        ranges: &[Range<i64>],
        directory_writes: &mut [DirectoryWrite],
    ) -> Result<()> {
        directory_writes.sort_unstable_by_key(|write| write.sectors.start);
        if directory_writes
            .windows(2)
            .any(|pair| pair[0].sectors.end > pair[1].sectors.start)
        {
            return Err(invalid(
                "planned directory writes overlap; check for a duplicate live directory link",
            ));
        }
        let changed_directories: HashSet<_> =
            directory_writes.iter().map(|write| write.owner).collect();
        let mut confirmed = 0;
        self.visit_live_extents(true, &changed_directories, |owner, extent| {
            if extent.is_empty() {
                return Ok(());
            }
            let kind = match owner {
                Owner::Directory(_) => "directory",
                Owner::File { .. } => "file",
            };
            let first = directory_writes.partition_point(|write| write.sectors.end <= extent.start);
            let overlapping = directory_writes[first..].iter()
                .take_while(|write| write.sectors.start < extent.end);
            for write in overlapping {
                let sectors = &write.sectors;
                if !matches!(owner, Owner::Directory(cluster) if cluster == write.owner) {
                    return Err(RedSeaError::InvariantViolation {
                        message: format!(
                            "cannot change directory sectors [{}, {}): live {kind} owns sectors [{}, {})",
                            sectors.start, sectors.end,
                            extent.start.max(sectors.start), extent.end.min(sectors.end)
                        ),
                    });
                }
                if sectors.start < extent.start || sectors.end > extent.end {
                    return Err(invalid("write exceeds the live directory extent"));
                }
                confirmed += 1;
            }
            let i = ranges.partition_point(|range| range.end <= extent.start);
            if let Some(range) = ranges.get(i).filter(|r| r.start < extent.end) {
                let start = extent.start.max(range.start);
                let end = extent.end.min(range.end);
                return Err(RedSeaError::InvariantViolation {
                    message: format!(
                        "bitmap marks sectors [{start}, {end}) as free within live {kind} extent [{}, {})",
                        extent.start, extent.end,
                    ),
                });
            }
            Ok(())
        })?;
        if confirmed != directory_writes.len() {
            return Err(invalid("directory is not reachable from the live root"));
        }
        Ok(())
    }

    /// A conversion may reuse or release its source extent and update its
    /// parent record, provided no other live record claims those sectors.
    pub(super) fn check_conversion_ownership(
        &mut self,
        parent: i64,
        index: usize,
        sector: i64,
        old: &Range<i64>,
        new: &Range<i64>,
    ) -> Result<()> {
        let mut found_parent = false;
        self.visit_live_extents(false, &HashSet::new(), |owner, extent| {
            let overlaps_file = (extent.start < old.end && old.start < extent.end)
                || (extent.start < new.end && new.start < extent.end);
            match owner {
                Owner::Directory(dir) => {
                    found_parent |= dir == parent;
                    if overlaps_file || (dir != parent && extent.contains(&sector)) {
                        return Err(invalid("conversion overlaps a live directory extent"));
                    }
                }
                Owner::File {
                    parent: dir,
                    index: i,
                } => {
                    if (dir, i) != (parent, index) && (overlaps_file || extent.contains(&sector)) {
                        return Err(invalid("conversion overlaps another live file's extent"));
                    }
                }
            }
            Ok(())
        })?;
        if !found_parent {
            return Err(invalid("file's parent is not reachable from the live root"));
        }
        Ok(())
    }

    fn visit_live_extents(
        &mut self,
        allow_absent_children: bool,
        changed_directories: &HashSet<i64>,
        mut visit: impl FnMut(Owner, Range<i64>) -> Result<()>,
    ) -> Result<()> {
        let mut pending = vec![(self.boot().root_clus, None)];
        let mut visited = HashSet::new();
        while let Some((dir, size_hint)) = pending.pop() {
            if !visited.insert(dir) {
                if changed_directories.contains(&dir) {
                    return Err(invalid(
                        "another live directory link references the directory being changed",
                    ));
                }
                continue;
            }
            let (size, entries) = match self.read_dir_with_size(dir) {
                Err(RedSeaError::Io(error))
                    if allow_absent_children
                        && error.kind() == ErrorKind::UnexpectedEof
                        && self.directory_body_is_absent(dir)? =>
                {
                    let Some(size) = size_hint else {
                        return Err(error.into());
                    };
                    // No child records exist in the backing. Protect the extent
                    // claimed by this incoming record, including any later aliases.
                    visited.remove(&dir);
                    (size, Vec::new())
                }
                result => result?,
            };
            visit(Owner::Directory(dir), allocated_extent(dir, size)?)?;
            for (index, entry) in entries.into_iter().enumerate() {
                if entry.attr.is_deleted() || matches!(entry.name.as_slice(), b"." | b"..") {
                    continue;
                }
                if entry.attr.is_dir() {
                    pending.push((entry.clus, Some(entry.size)));
                } else {
                    visit(Owner::File { parent: dir, index }, file_extent(&entry)?)?;
                }
            }
        }
        Ok(())
    }
}
