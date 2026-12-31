//! Iterative traversal shared by filesystem searches and tree listings.

use std::collections::HashSet;
use std::io::{Read, Seek};

use crate::{DirEntry, EntryVisibility, RedSeaError, RedSeaImage, Result};

/// Read the children of a directory in disk order, omitting structural entries.
///
/// # Errors
/// Propagates directory read errors.
pub fn read_children<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    clus: i64,
    visibility: EntryVisibility,
) -> Result<Vec<DirEntry>> {
    let mut entries = image.read_dir(clus)?;
    entries.retain(|e| {
        !matches!(e.name.as_slice(), b"." | b"..")
            && match visibility {
                EntryVisibility::LiveOnly => !e.attr.is_deleted(),
                EntryVisibility::IncludeDeleted => true,
                EntryVisibility::DeletedOnly => e.attr.is_deleted(),
            }
    });
    Ok(entries)
}

/// One entry encountered during traversal or the end of a directory's children.
pub enum WalkEvent<'a> {
    /// A child in disk order, before visiting its descendants.
    Entry {
        /// On-disk metadata.
        entry: DirEntry,
        /// Raw path including the starting prefix.
        path: &'a [u8],
        /// Cluster containing the entry.
        parent_clus: i64,
        /// Distance below the starting directory, with direct children at one.
        depth: usize,
        /// The directory cluster was already encountered and will be skipped.
        repeated: bool,
    },
    /// All children of a reported directory or the starting directory have been visited.
    EndDirectory,
}

/// Traversal settings for a whole volume or a subtree.
#[derive(Default)]
pub struct WalkOptions {
    /// Raw path of the starting directory, empty for the root.
    pub path_prefix: Vec<u8>,
    /// Ancestors of the starting directory, excluded from recursive descent.
    pub ancestors: HashSet<i64>,
    /// Visit directories at this depth without reading their contents.
    pub max_depth: Option<usize>,
    /// Which entries to report. A deleted-only walk searches inside live
    /// directories without emitting events for them. Deleted directories are leaves.
    pub visibility: EntryVisibility,
}

/// Walk descendants in depth-first disk order. Each directory body is visited
/// at most once, even if several entries link to the same cluster.
///
/// # Errors
/// Returns the first directory read or visitor error.
pub fn walk_directory<R: Read + Seek, E: From<RedSeaError>>(
    image: &mut RedSeaImage<R>,
    root: i64,
    options: WalkOptions,
    mut visit: impl FnMut(WalkEvent<'_>) -> std::result::Result<(), E>,
) -> std::result::Result<(), E> {
    if options.max_depth == Some(0) {
        return Ok(());
    }
    let mut visited = options.ancestors;
    visited.insert(root);
    let mut path = options.path_prefix;
    let deleted_only = options.visibility == EntryVisibility::DeletedOnly;
    let traversal_visibility = if deleted_only {
        EntryVisibility::IncludeDeleted
    } else {
        options.visibility
    };
    let children = read_children(image, root, traversal_visibility)?;
    let mut stack = vec![(root, path.len(), children.into_iter())];
    while let Some((parent, parent_len, siblings)) = stack.last_mut() {
        let Some(entry) = siblings.next() else {
            stack.pop();
            if !deleted_only || stack.is_empty() {
                visit(WalkEvent::EndDirectory)?;
            }
            continue;
        };
        path.truncate(*parent_len);
        path.push(b'/');
        path.extend_from_slice(&entry.name);
        let parent_clus = *parent;
        let depth = stack.len();
        let descend = entry.attr.is_dir()
            && !entry.attr.is_deleted()
            && options.max_depth.is_none_or(|limit| depth < limit);
        let clus = entry.clus;
        let repeated = descend && !visited.insert(clus);
        if !deleted_only || entry.attr.is_deleted() {
            visit(WalkEvent::Entry {
                entry,
                path: &path,
                parent_clus,
                depth,
                repeated,
            })?;
        }
        if descend && !repeated {
            let children = read_children(image, clus, traversal_visibility)?;
            stack.push((clus, path.len(), children.into_iter()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RedSeaFormatter;
    use std::io::Cursor;

    #[test]
    fn deleted_only_walk_finds_nested_records_and_treats_deleted_directories_as_leaves() {
        let mut storage = Cursor::new(vec![0; 64 * crate::SECTOR_SIZE]);
        RedSeaFormatter::format(&mut storage, 64, 0, 0).unwrap();
        let mut image = RedSeaImage::mount(storage, 0).unwrap();
        let root = image.boot().root_clus;
        image.add_file(b"old", b"root file").unwrap();
        image.delete(b"old").unwrap();
        let live = image.mkdir(b"live").unwrap();
        image.add_file_in(live, b"keep", b"live file").unwrap();
        let nested = image.mkdir_in(live, b"nested").unwrap();
        image.add_file_in(nested, b"old", b"deep file").unwrap();
        image.delete_in(nested, b"old").unwrap();
        let removed = image.mkdir_in(live, b"removed").unwrap();
        image
            .add_file_in(removed, b"hidden", b"old contents")
            .unwrap();
        image.rmdir_recursive_in(live, b"removed").unwrap();

        let mut paths = Vec::new();
        let mut ends = 0;
        let options = WalkOptions {
            visibility: EntryVisibility::DeletedOnly,
            ..WalkOptions::default()
        };
        walk_directory(&mut image, root, options, |event| {
            match event {
                WalkEvent::Entry {
                    entry,
                    path,
                    depth,
                    parent_clus,
                    ..
                } => {
                    assert!(entry.attr.is_deleted());
                    paths.push((path.to_vec(), depth, parent_clus));
                }
                WalkEvent::EndDirectory => ends += 1,
            }
            Ok::<(), RedSeaError>(())
        })
        .unwrap();
        assert_eq!(
            paths,
            [
                (b"/old".to_vec(), 1, root),
                (b"/live/nested/old".to_vec(), 3, nested),
                (b"/live/removed".to_vec(), 2, live),
            ]
        );
        assert_eq!(ends, 1);
    }
}
