//! Build an independent subtree, then publish it with one parent entry.

use std::collections::HashSet;
use std::io::{Read, Seek, Write};
use std::ops::Range;

use crate::fs::READ_CHUNK;

use super::{
    DIR_ENTRY_SIZE, DirEntry, RedSeaError, RedSeaImage, Result, SECTOR_SIZE, attr_raw,
    build_dir_entry_with_attr, build_renamed_entry, set_bit, validate_destination_name,
    validate_filename,
};

/// Children are appended together, in disk order. Indices let us walk very
/// deep trees iteratively and resolve every new cluster before encoding links.
struct Node {
    entry: DirEntry,
    original_clus: i64,
    parent: Option<usize>,
    children: Range<usize>,
}

impl Node {
    fn new(entry: DirEntry, parent: Option<usize>) -> Self {
        Self {
            original_clus: entry.clus,
            entry,
            parent,
            children: 0..0,
        }
    }
}

fn invalid(message: &str) -> RedSeaError {
    RedSeaError::InvariantViolation {
        message: message.into(),
    }
}

fn sectors(bytes: i64) -> Result<usize> {
    Ok(usize::try_from(bytes)
        .map_err(|_| invalid("copy entry has invalid size"))?
        .div_ceil(SECTOR_SIZE)
        .max(1))
}

impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Recursively copy a live directory within this image, optionally under
    /// a new name. Return the destination **parent's** cluster after any growth.
    /// File data, raw names, attributes and timestamps are copied. Deleted
    /// entries are omitted, and directory self/parent links are rebuilt.
    /// The destination name and every live subdirectory name the copy would
    /// reproduce must start with a byte other than `.`. An existing dotted
    /// source directory can be copied under a valid destination name.
    ///
    /// The source and destination parents may coincide if the names differ.
    /// Destination entries are never overwritten. A copy into the source or
    /// its descendants is refused, including when the new name differs.
    ///
    /// The operation stages writes, including any destination growth. File
    /// payloads are copied in chunks. The rollback journal spills to temporary
    /// storage above 1 MiB. Directory records, allocation maps, and the index
    /// of staged writes still require memory proportional to their counts.
    /// Validation and allocation errors leave the image unchanged. Commit writes
    /// the new parent entry last; on I/O failure it attempts to restore the
    /// original sectors. As with other RedSea mutations, this is not a durable
    /// transaction across a power loss. Use a fully backed, writable image.
    ///
    /// # Errors
    /// Returns an error for invalid names or directory references, cycles,
    /// a missing source, a name collision, insufficient contiguous space,
    /// inconsistent source allocations or an I/O failure.
    pub fn copy_dir_in(
        &mut self,
        src_parent: i64,
        src_name: &[u8],
        dst_parent: i64,
        dst_name: &[u8],
    ) -> Result<i64> {
        self.copy_entry_in(src_parent, src_name, dst_parent, dst_name, true)
    }

    /// Copy one live file, preserving its stored bytes, attributes and timestamp.
    /// Returns the destination parent's cluster after any growth.
    ///
    /// # Errors
    /// See [`Self::copy_dir_in`] for name, allocation and I/O errors.
    pub fn copy_file_in(
        &mut self,
        src_parent: i64,
        src_name: &[u8],
        dst_parent: i64,
        dst_name: &[u8],
    ) -> Result<i64> {
        self.copy_entry_in(src_parent, src_name, dst_parent, dst_name, false)
    }

    fn copy_entry_in(
        &mut self,
        src_parent: i64,
        src_name: &[u8],
        dst_parent: i64,
        dst_name: &[u8],
        directory: bool,
    ) -> Result<i64> {
        validate_filename(src_name)?;
        validate_destination_name(dst_name, directory)?;
        self.with_staged_writes(|img| {
            img.copy_entry(src_parent, src_name, dst_parent, dst_name, directory)
        })
    }

    fn copy_entry(
        &mut self,
        src_parent: i64,
        src_name: &[u8],
        dst_parent: i64,
        dst_name: &[u8],
        directory: bool,
    ) -> Result<i64> {
        let source = self
            .read_dir(src_parent)?
            .into_iter()
            .find(|e| e.name == src_name && !e.attr.is_deleted())
            .ok_or_else(|| RedSeaError::PathNotFound {
                path: String::from_utf8_lossy(src_name).into_owned(),
            })?;
        if source.attr.is_dir() != directory {
            return Err(invalid(if directory {
                "recursive copy requires a source directory"
            } else {
                "file copy requires a source file"
            }));
        }
        let destination = self.read_dir(dst_parent)?;
        if destination
            .iter()
            .any(|e| !e.attr.is_deleted() && e.name == dst_name)
        {
            return Err(invalid(
                "an entry with that name already exists in the destination",
            ));
        }

        let mut bitmap = self.read_bitmap()?;
        for parent in [src_parent, dst_parent] {
            self.check_directory_allocation(&bitmap, parent)?;
        }
        let mut nodes = self.collect_copy_nodes(source, src_parent, dst_parent, &bitmap)?;
        nodes[0].entry.name = dst_name.to_vec();

        // Growing first may relocate the destination. Its new cluster and
        // updated bitmap must be used for both allocation and the new '..'.
        let slot = destination.len() + 1;
        let mut dst = dst_parent;
        if self.append_needs_growth(dst, slot)? {
            dst = self.grow_dir(dst)?;
            bitmap = self.read_bitmap()?;
        }
        let mut allocations = Vec::with_capacity(nodes.len());
        for node in &mut nodes {
            let count = sectors(node.entry.size)?;
            let (bit, allocation) = self.find_free_contiguous_run(&bitmap, count)?;
            for i in bit..bit + count {
                set_bit(&mut bitmap, i);
            }
            node.entry.clus = allocation.start;
            allocations.push(allocation);
        }
        // First-fit can fill an earlier, smaller gap on a later node.
        // Check the entire copy against live owners in one directory walk.
        allocations.sort_unstable_by_key(|range| range.start);
        let (sector, offset) = self.locate_dir_slot(dst, slot)?;
        self.check_append_ownership(dst, sector, offset, &allocations)?;
        for node in &nodes {
            if node.entry.attr.is_dir() {
                let parent = node.parent.map_or(dst, |i| nodes[i].entry.clus);
                self.write_copied_directory(node, &nodes[node.children.clone()], parent)?;
            } else {
                self.write_copied_file(node)?;
            }
        }
        self.write_sectors(self.boot().drv_offset + 1, &bitmap)?;
        let entry = build_renamed_entry(&nodes[0].entry, dst_name);
        self.write_appended_entry(sector, offset, &entry)?;
        Ok(dst)
    }

    pub(super) fn check_directory_allocation(&mut self, bitmap: &[u8], clus: i64) -> Result<()> {
        let (_, end) = self.directory_extent(clus)?;
        self.allocated_extent_bits(
            bitmap,
            clus,
            usize::try_from(end - clus).map_err(|_| invalid("invalid source directory extent"))?,
        )
        .map(|_| ())
    }

    /// Return a live extent's bitmap range after checking that each sector
    /// belongs to the volume and is marked allocated.
    pub(super) fn allocated_extent_bits(
        &self,
        bitmap: &[u8],
        clus: i64,
        count: usize,
    ) -> Result<Range<usize>> {
        if clus < self.boot().data_area() || clus >= self.boot().volume_end() {
            return Err(invalid(
                "file or directory extent starts outside the data area",
            ));
        }
        let available = self.boot().volume_end() - clus;
        if i64::try_from(count).map_or(true, |n| n > available) {
            return Err(invalid("file or directory extent exceeds the volume"));
        }
        let bit = usize::try_from(clus - self.bitmap_offset_base()?)
            .map_err(|_| invalid("bitmap index outside supported range"))?;
        let end = bit
            .checked_add(count)
            .ok_or_else(|| invalid("bitmap range overflow"))?;
        if !(bit..end).all(|i| bitmap.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)) {
            return Err(invalid("live extent is marked free in the bitmap"));
        }
        Ok(bit..end)
    }

    fn collect_copy_nodes(
        &mut self,
        source: DirEntry,
        src_parent: i64,
        dst: i64,
        bitmap: &[u8],
    ) -> Result<Vec<Node>> {
        let mut nodes = vec![Node::new(source, None)];
        let mut seen = HashSet::from([src_parent, self.boot().root_clus]);
        let mut i = 0;
        while i < nodes.len() {
            let entry = &nodes[i].entry;
            let clus = entry.clus;
            if entry.attr.is_dir() {
                if clus == dst {
                    return Err(invalid(
                        "cannot copy a folder into itself or its descendant",
                    ));
                }
                if !seen.insert(clus) {
                    return Err(invalid("source contains a repeated directory cluster"));
                }
                self.check_directory_allocation(bitmap, clus)?;
                let start = nodes.len();
                let mut names = HashSet::new();
                for child in self.read_dir(clus)? {
                    if child.attr.is_deleted() || child.name == b".." {
                        continue;
                    }
                    validate_destination_name(&child.name, child.attr.is_dir())?;
                    if !names.insert(child.name.clone()) {
                        return Err(invalid("duplicate live name in source directory"));
                    }
                    nodes.push(Node::new(child, Some(i)));
                }
                let children = start..nodes.len();
                // Self, parent, children, and the zero-name end marker.
                let size = (children.len() + 3)
                    .div_ceil(SECTOR_SIZE / DIR_ENTRY_SIZE)
                    .checked_mul(SECTOR_SIZE)
                    .and_then(|n| i64::try_from(n).ok())
                    .ok_or_else(|| invalid("copied directory size overflow"))?;
                nodes[i].children = children;
                nodes[i].entry.size = size;
            } else if !super::ownership::file_extent(entry)?.is_empty() {
                self.allocated_extent_bits(bitmap, clus, sectors(entry.size)?)?;
            }
            i += 1;
        }
        Ok(nodes)
    }

    fn write_copied_directory(
        &mut self,
        node: &Node,
        children: &[Node],
        parent: i64,
    ) -> Result<()> {
        let entry = &node.entry;
        // The self-entry and the parent's entry can carry different metadata
        // on a foreign volume. Preserve each record's attributes and date.
        let mut original_self = DirEntry::parse(&self.read_sectors(node.original_clus, 1)?)?;
        original_self.clus = entry.clus;
        original_self.size = entry.size;
        let own = build_renamed_entry(&original_self, &entry.name);
        let up = build_dir_entry_with_attr(attr_raw::DIR | attr_raw::CONTIGUOUS, b"..", parent, 0);
        let mut records = [own, up].into_iter().chain(
            children
                .iter()
                .map(|child| build_renamed_entry(&child.entry, &child.entry.name)),
        );
        let mut remaining =
            usize::try_from(entry.size).map_err(|_| invalid("invalid directory size"))?;
        let mut buffer = vec![0; remaining.min(READ_CHUNK)];
        let mut cluster = entry.clus;
        while remaining != 0 {
            let chunk = remaining.min(buffer.len());
            let (slots, _) = buffer[..chunk].as_chunks_mut::<DIR_ENTRY_SIZE>();
            for slot in slots {
                // The zero-name terminator and the rest of the final sector are cleared.
                *slot = records.next().unwrap_or([0; DIR_ENTRY_SIZE]);
            }
            self.write_sectors(cluster, &buffer[..chunk])?;
            cluster += i64::try_from(chunk / SECTOR_SIZE).expect("bounded I/O chunk");
            remaining -= chunk;
        }
        Ok(())
    }

    fn write_copied_file(&mut self, node: &Node) -> Result<()> {
        let size = usize::try_from(node.entry.size).map_err(|_| invalid("invalid file size"))?;
        if size == 0 {
            return self.write_sectors(node.entry.clus, &[0; SECTOR_SIZE]);
        }
        // Only file bytes belong to the clone; clear unused last-sector bytes.
        for start in (0..size).step_by(READ_CHUNK) {
            let offset = i64::try_from(start / SECTOR_SIZE).expect("offset within i64 file size");
            let len = (size - start).min(READ_CHUNK);
            let mut body =
                self.read_sectors(node.original_clus + offset, len.div_ceil(SECTOR_SIZE))?;
            body[len..].fill(0);
            self.write_sectors(node.entry.clus + offset, &body)?;
        }
        Ok(())
    }
}
