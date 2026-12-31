//! Find live files and directories by their on-disk names.

use std::io::{self, Read, Seek};

use crate::walk::{WalkEvent, WalkOptions, walk_directory};
use crate::{DirEntry, RedSeaError, RedSeaImage, Result};

/// A matching live entry and its location on the volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchHit {
    /// Absolute path with the original on-disk filename bytes.
    pub path: Vec<u8>,
    /// Cluster of the directory containing the entry.
    pub parent_clus: i64,
    /// Entry metadata at search time.
    pub entry: DirEntry,
}

/// Resolve a root-relative folder path by following live child records.
/// Returns each directory entry from the root to the target, excluding the root itself.
///
/// # Errors
/// Returns an error for missing folders, structural path components, or an image read failure.
pub fn resolve_folder<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    path: &[u8],
) -> Result<Vec<DirEntry>> {
    resolve_folder_while(image, path, || Ok(()))
}

fn resolve_folder_while<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    path: &[u8],
    mut check_cancelled: impl FnMut() -> Result<()>,
) -> Result<Vec<DirEntry>> {
    let mut trail = Vec::new();
    let mut parent = image.boot().root_clus;
    for component in path
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
    {
        check_cancelled()?;
        let entry = image
            .read_dir(parent)?
            .into_iter()
            .find(|entry| entry.is_live_child_dir() && entry.name == component)
            .ok_or_else(|| RedSeaError::PathNotFound {
                path: String::from_utf8_lossy(path).into_owned(),
            })?;
        parent = entry.clus;
        trail.push(entry);
    }
    Ok(trail)
}

/// Search descendants of `scope` in depth-first disk order. The scope itself
/// is excluded. Matching uses [`matches_name`] and leaves file contents unread.
///
/// # Errors
/// Returns an error for an empty pattern, a pattern containing a path separator,
/// or an unreadable scope or subtree.
/// A false `keep_searching` result interrupts the search without publishing partial matches.
pub fn find_names_while<R: Read + Seek>(
    image: &mut RedSeaImage<R>,
    scope: impl AsRef<[u8]>,
    pattern: &[u8],
    ignore_case: bool,
    mut keep_searching: impl FnMut() -> bool,
) -> Result<Vec<SearchHit>> {
    if pattern.is_empty() || pattern.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "enter a filename pattern without /",
        )
        .into());
    }
    let mut check_cancelled = || -> Result<()> {
        if keep_searching() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::Interrupted, "volume search cancelled").into())
        }
    };
    let mut walk = WalkOptions::default();
    let mut parent = image.boot().root_clus;
    for entry in resolve_folder_while(image, scope.as_ref(), &mut check_cancelled)? {
        walk.ancestors.insert(parent);
        walk.path_prefix.push(b'/');
        walk.path_prefix.extend_from_slice(&entry.name);
        parent = entry.clus;
    }
    let mut hits = Vec::new();
    check_cancelled()?;
    walk_directory(image, parent, walk, |event| {
        check_cancelled()?;
        if let WalkEvent::Entry {
            entry,
            path,
            parent_clus,
            ..
        } = event
            && matches_name(pattern, &entry.name, ignore_case)
        {
            hits.push(SearchHit {
                path: path.to_vec(),
                parent_clus,
                entry,
            });
        }
        Ok::<(), RedSeaError>(())
    })?;
    Ok(hits)
}

/// Match the entire on-disk name. `?` consumes one byte and `*` consumes any
/// number of bytes, including zero. Case-insensitive matching folds ASCII only.
#[must_use]
pub fn matches_name(pattern: &[u8], name: &[u8], ignore_case: bool) -> bool {
    let literal_matches = |a: u8, b: u8| {
        if ignore_case {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    };
    let mut pattern_pos = 0;
    let mut name_pos = 0;
    let mut last_star = None;

    while name_pos < name.len() {
        let token = pattern.get(pattern_pos);
        if token == Some(&b'*') {
            // First try an empty match. If the suffix fails, resume just
            // after this star and give it one more byte of the name.
            pattern_pos += 1;
            last_star = Some((pattern_pos, name_pos));
        } else if token.is_some_and(|&b| b == b'?' || literal_matches(b, name[name_pos])) {
            pattern_pos += 1;
            name_pos += 1;
        } else if let Some((suffix, consumed_to)) = &mut last_star {
            *consumed_to += 1;
            name_pos = *consumed_to;
            pattern_pos = *suffix;
        } else {
            return false;
        }
    }
    pattern[pattern_pos..].iter().all(|&b| b == b'*')
}

#[cfg(test)]
mod tests {
    use super::matches_name as matches;
    use super::{find_names_while, resolve_folder};
    use crate::{RedSeaError, RedSeaFormatter, RedSeaImage, SECTOR_SIZE};
    use std::io::{Cursor, ErrorKind};

    #[test]
    fn literal_matches_are_case_sensitive_and_cover_the_entire_name() {
        assert!(matches(b"a.[b]", b"a.[b]", false));
        assert!(!matches(b"Blk", b"BlkDev", false));
        assert!(!matches(b"Dev", b"BlkDev", false));
        assert!(!matches(b"blkdev", b"BlkDev", false));
    }

    #[test]
    fn stars_match_zero_or_more_bytes_and_retry_the_suffix() {
        assert!(matches(b"**", b"", false));
        assert!(matches(b"*.HC.Z", b"FileSysRedSea.HC.Z", false));
        assert!(matches(b"a**b*", b"ab", false));
        assert!(matches(b"*ab?c", b"abXabYc", false));
        assert!(!matches(b"*ab?c", b"abXabYcd", false));
        assert!(!matches(b"*?*", b"", false));
        assert!(matches(b"*ab?c", b"AbXABYC", true));
    }

    #[test]
    fn question_marks_match_individual_bytes() {
        assert!(matches(b"a?b", b"a\xffb", false));
        assert!(!matches(b"a?b", b"ab", false));
        assert!(!matches(b"?", "é".as_bytes(), false));
        assert!(matches(b"??", "é".as_bytes(), false));
    }

    #[test]
    fn scoped_search_keeps_raw_names_and_live_entry_identity() {
        let mut storage = Cursor::new(vec![0; 64 * SECTOR_SIZE]);
        RedSeaFormatter::format(&mut storage, 64, 0, 0).unwrap();
        let mut image = RedSeaImage::mount(storage, 0).unwrap();
        let scope = image.mkdir(b"Scope\xff").unwrap();
        let nested = image.mkdir_in(scope, b"MatchDir").unwrap();
        image.add_file(b"MatchOutside", b"other folder").unwrap();
        image.add_file_in(nested, b"MatchGone", b"deleted").unwrap();
        image.delete_in(nested, b"MatchGone").unwrap();
        image.add_file_in(nested, b"Match\xfe", b"live").unwrap();

        let hits = find_names_while(&mut image, b"//Scope\xff/", b"m?tch*", true, || true).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, b"/Scope\xff/MatchDir");
        assert_eq!(hits[0].parent_clus, scope);
        assert!(hits[0].entry.attr.is_dir());
        assert_eq!(hits[1].path, b"/Scope\xff/MatchDir/Match\xfe");
        assert_eq!(hits[1].parent_clus, nested);
        assert_eq!(hits[1].entry.name, b"Match\xfe");
        let trail = resolve_folder(&mut image, &hits[0].path).unwrap();
        assert_eq!(trail.last(), Some(&hits[0].entry));
        assert!(resolve_folder(&mut image, &hits[1].path).is_err());
        assert_eq!(
            find_names_while(&mut image, b"/Scope\xff", b"m?tch*", false, || true).unwrap(),
            []
        );

        let mut checks = 0;
        let error = find_names_while(&mut image, "/", b"*", false, || {
            checks += 1;
            checks < 3
        })
        .unwrap_err();
        assert!(matches!(error, RedSeaError::Io(e) if e.kind() == ErrorKind::Interrupted));
    }
}
