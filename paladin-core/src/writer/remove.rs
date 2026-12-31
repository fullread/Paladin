//! Validate live directory links before tombstoning a subtree leaf-first.

use std::collections::HashMap;
use std::io::{Read, Seek, Write};

use super::{
    DIR_ENTRY_SIZE, DirectoryWrite, RedSeaError, RedSeaImage, Result, SECTOR_SIZE, attr_raw,
    validate_filename,
};

const SLOTS_PER_SECTOR: usize = SECTOR_SIZE / DIR_ENTRY_SIZE;

fn invalid(message: impl Into<String>) -> RedSeaError {
    RedSeaError::InvariantViolation {
        message: message.into(),
    }
}

impl<RW: Read + Write + Seek> RedSeaImage<RW> {
    /// Recursively soft-delete the named live directory and its descendants.
    /// The target and its ancestors must have unique live paths from the boot
    /// root. Every directory in the selected subtree must have one live parent.
    /// Structural `..` records may point to a parent's old location.
    ///
    /// An iterative traversal collects the directory-entry slots and checks
    /// exclusive live directory ownership of every sector containing them.
    /// The staged commit sets the DELETED attribute from leaves to root,
    /// preserving file data, entry metadata and allocations apart from that flag.
    ///
    /// # Errors
    /// Returns an error for an invalid or ambiguous target, repeated directory
    /// links, overlapping record sectors, or unreadable records. Validation failures leave the
    /// image unchanged. A commit I/O failure attempts to restore the original
    /// sectors, as for other staged directory operations.
    pub fn rmdir_recursive_in(&mut self, parent_clus: i64, name: &[u8]) -> Result<()> {
        validate_filename(name)?;
        let entries = self.read_dir(parent_clus)?;
        let mut matches = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.attr.is_deleted() && e.name == name);
        let (index, target) = matches.next().ok_or_else(|| {
            invalid(format!(
                "entry {:?} not found in directory at cluster {parent_clus}",
                String::from_utf8_lossy(name)
            ))
        })?;
        if matches.next().is_some() {
            return Err(invalid(
                "recursive deletion target has a duplicate live name",
            ));
        }
        if !target.attr.is_dir() {
            return Err(invalid(format!(
                "cannot rmdir_recursive non-directory {:?}: use delete_in for files",
                String::from_utf8_lossy(name)
            )));
        }

        // Inventory every incoming directory link, including links from outside
        // the selected tree. An unrelated shared subtree does not block deletion.
        let mut parents = HashMap::new();
        self.visit_live_directory_links(|parent, _, entry| {
            parents
                .entry(entry.clus)
                .and_modify(|p| *p = None)
                .or_insert(Some(parent));
            Ok(())
        })?;
        let root = self.boot().root_clus;
        if parents.contains_key(&root) {
            return Err(invalid(
                "ordinary directory link points back to the boot root",
            ));
        }
        let mut take_parent = |dir: i64| {
            parents.remove(&dir).flatten().ok_or_else(|| {
                invalid(format!(
                    "directory at cluster {dir} is unreachable or has repeated live links"
                ))
            })
        };
        let mut ancestor = parent_clus;
        while ancestor != root {
            ancestor = take_parent(ancestor)?;
        }

        // Each item holds slots to tombstone in one directory. Visit parents
        // before children, then commit in reverse so a parent link goes last.
        let mut plan = vec![(parent_clus, vec![index + 1])];
        let mut pending = vec![(parent_clus, target.clus)];
        while let Some((expected_parent, dir)) = pending.pop() {
            if take_parent(dir)? != expected_parent {
                return Err(invalid(format!(
                    "live parent changed for directory at cluster {dir}"
                )));
            }
            let mut slots = Vec::new();
            for (i, entry) in self.read_dir(dir)?.into_iter().enumerate() {
                if entry.attr.is_deleted() || entry.name == b".." {
                    continue;
                }
                validate_filename(&entry.name)?;
                slots.push(i + 1); // read_dir omits slot zero, the self record.
                if entry.attr.is_dir() {
                    pending.push((dir, entry.clus));
                }
            }
            plan.push((dir, slots));
        }

        let mut sectors = Vec::new();
        let mut ownership = Vec::new();
        for (parent, slots) in plan.iter().rev() {
            for group in slots.chunk_by(|a, b| a / SLOTS_PER_SECTOR == b / SLOTS_PER_SECTOR) {
                let (sector, _) = self.locate_dir_slot(*parent, group[0])?;
                sectors.push((sector, group));
                ownership.push(DirectoryWrite::new(*parent, sector, 1)?);
            }
        }
        // Check the complete plan while every live record is still visible.
        self.check_allocation_ownership(&[], &mut ownership)?;
        self.with_staged_writes(|staged| {
            for (sector, slots) in sectors {
                let mut bytes = staged.read_sectors(sector, 1)?;
                for &slot in slots {
                    let offset = (slot % SLOTS_PER_SECTOR) * DIR_ENTRY_SIZE;
                    let attrs = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
                    bytes[offset..offset + 2]
                        .copy_from_slice(&(attrs | attr_raw::DELETED).to_le_bytes());
                }
                staged.write_sectors(sector, &bytes)?;
            }
            Ok(())
        })
    }
}
