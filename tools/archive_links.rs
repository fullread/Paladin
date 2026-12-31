use std::{collections::BTreeMap, fmt, fs, io::Write, path::Path};

use anyhow::{Context, Result, ensure};

const GUI_TESTS: &str = "paladin-gui/src/app/readonly_tests.rs";
const PREVIEWS: &str = "**Read-only GUI previews.**";
const COLUMNS: [&str; 4] = [
    "Valid, flag clear",
    "Valid, flag set",
    "Damaged, flag clear",
    "Damaged, flag set",
];

// Each row names the four read_only_preview_* tests in COLUMNS order.
const CASES: [(&str, [&str; 4]); 8] = [
    (
        "Extensionless (`host`, `flagged`)",
        [
            "shows_only_stored_bytes_for_an_unflagged_archive_without_a_suffix",
            "expands_a_flagged_archive_without_a_suffix_by_default",
            "shows_only_stored_bytes_for_a_damaged_unflagged_extensionless_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_extensionless_archive",
        ],
    ),
    (
        "`host.HC`",
        [
            "shows_only_stored_bytes_for_an_unflagged_hc_archive",
            "expands_a_flagged_hc_archive_by_default",
            "shows_only_stored_bytes_for_a_damaged_unflagged_hc_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_hc_archive",
        ],
    ),
    (
        "`host.Z`",
        [
            "expands_an_unflagged_single_dot_archive_by_default",
            "expands_a_flagged_single_dot_archive_by_default",
            "shows_stored_bytes_and_error_for_a_damaged_unflagged_single_dot_z_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_single_dot_z_archive",
        ],
    ),
    (
        "`host.z`",
        [
            "shows_only_stored_bytes_for_an_unflagged_lowercase_z_archive",
            "expands_a_flagged_lowercase_z_archive_by_default",
            "shows_only_stored_bytes_for_a_damaged_unflagged_lowercase_z_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_lowercase_z_archive",
        ],
    ),
    (
        "`host.HC.Z`",
        [
            "expands_an_unflagged_hc_z_archive_by_default",
            "expands_a_flagged_hc_z_archive_by_default",
            "shows_stored_bytes_and_error_for_a_damaged_unflagged_hc_z_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_hc_z_archive",
        ],
    ),
    (
        "`host.HC.z`",
        [
            "shows_only_stored_bytes_for_an_unflagged_hc_lowercase_z_archive",
            "expands_a_flagged_hc_lowercase_z_archive_by_default",
            "shows_only_stored_bytes_for_a_damaged_unflagged_hc_lowercase_z_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_hc_lowercase_z_archive",
        ],
    ),
    (
        "`host..Z`",
        [
            "expands_an_unflagged_double_dot_z_archive_by_default",
            "expands_a_flagged_double_dot_z_archive_by_default",
            "shows_stored_bytes_and_error_for_a_damaged_unflagged_double_dot_z_archive",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_double_dot_z_archive",
        ],
    ),
    (
        "`host..z`",
        [
            "shows_only_stored_bytes_for_an_unflagged_double_dot_lowercase_z_archive",
            "expands_a_flagged_double_dot_lowercase_z_archive_by_default",
            "shows_only_stored_bytes_for_a_damaged_unflagged_double_dot_lowercase_z",
            "shows_stored_bytes_and_error_for_a_damaged_flagged_double_dot_lowercase_z",
        ],
    ),
];

fn table_cells(line: &str) -> Option<Vec<&str>> {
    let row = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(row.split('|').map(str::trim).collect())
}

fn test_lines(source: &str) -> Result<BTreeMap<&str, usize>> {
    let mut tests = BTreeMap::new();
    let mut has_test_attribute = false;
    for (index, line) in source.lines().map(str::trim).enumerate() {
        if line.starts_with("#[") {
            has_test_attribute |= line == "#[test]";
            continue;
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if has_test_attribute {
            if let Some((name, _)) = line.strip_prefix("fn ").and_then(|s| s.split_once('('))
                && name.starts_with("read_only_preview_")
            {
                ensure!(
                    tests.insert(name.trim_end(), index + 1).is_none(),
                    "ambiguous #[test] fn {name} in {GUI_TESTS}"
                );
            }
            has_test_attribute = false;
        }
    }
    Ok(tests)
}

struct LinkEdit<'a> {
    filename: &'a str,
    column: &'static str,
    test: String,
    old_url: &'a str,
    new_url: String,
}

impl fmt::Display for LinkEdit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} / {}: found {}, expected {} for {}",
            self.filename, self.column, self.old_url, self.new_url, self.test
        )
    }
}

// Each result cell is one inline Markdown link. Reject ambiguous markup before editing.
fn link_url(cell: &str) -> Option<&str> {
    let (label, url) = cell
        .strip_prefix('[')?
        .strip_suffix(')')?
        .split_once("](")?;
    (!label.is_empty()
        && !label.contains(['[', ']'])
        && !url.is_empty()
        && !url.contains(['(', ')', '<', '>'])
        && !url.contains(char::is_whitespace))
    .then_some(url)
}

fn link_edits<'a>(spec: &'a str, source: &str) -> Result<Vec<LinkEdit<'a>>> {
    let mut lines = spec.lines();
    let is_intro = |line: &str| line.trim_start().starts_with(PREVIEWS);
    lines
        .find(|line| is_intro(line))
        .context("missing read-only GUI previews in REDSEA-SPEC.md")?;
    ensure!(
        !lines.clone().any(is_intro),
        "ambiguous read-only GUI previews section"
    );
    let header = lines
        .find(|line| !line.trim().is_empty())
        .and_then(table_cells)
        .context("missing archive recognition table")?;
    ensure!(
        header.first() == Some(&"Filename example") && header[1..] == COLUMNS,
        "unexpected archive recognition table columns"
    );
    let divider = lines
        .next()
        .and_then(table_cells)
        .context("missing table divider")?;
    ensure!(
        divider.len() == header.len()
            && divider
                .iter()
                .map(|cell| cell.trim_matches(':'))
                .all(|dashes| !dashes.is_empty() && dashes.bytes().all(|byte| byte == b'-')),
        "invalid table divider"
    );

    let tests = test_lines(source)?;
    let mut remaining = BTreeMap::from(CASES);
    let mut edits = Vec::new();
    for row in lines.map_while(table_cells) {
        let filename = row[0];
        let expected = remaining.remove(filename).with_context(|| {
            format!("unexpected or duplicate archive recognition row: {filename}")
        })?;
        ensure!(
            row.len() == header.len(),
            "wrong number of archive recognition columns for {filename}"
        );
        for ((cell, column), suffix) in row[1..].iter().zip(COLUMNS).zip(expected) {
            let test = format!("read_only_preview_{suffix}");
            let line = tests.get(test.as_str()).with_context(|| {
                format!("{filename} / {column}: missing #[test] fn {test} in {GUI_TESTS}")
            })?;
            let old_url = link_url(cell).with_context(|| {
                format!("{filename} / {column}: expected one inline link, found {cell}")
            })?;
            let new_url = format!("{GUI_TESTS}#L{line}");
            if old_url != new_url {
                edits.push(LinkEdit {
                    filename,
                    column,
                    test,
                    old_url,
                    new_url,
                });
            }
        }
    }
    ensure!(
        remaining.is_empty(),
        "missing archive recognition rows: {:?}",
        remaining.keys()
    );
    Ok(edits)
}

pub fn workspace_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn read_inputs(root: &Path, spec_path: &Path) -> Result<(String, String)> {
    let spec = fs::read_to_string(spec_path).context("read REDSEA-SPEC.md")?;
    let source = fs::read_to_string(root.join(GUI_TESTS)).context("read GUI regression tests")?;
    Ok((spec, source))
}

pub fn check(root: &Path) -> Result<()> {
    let (spec, source) = read_inputs(root, &root.join("REDSEA-SPEC.md"))?;
    let edits = link_edits(&spec, &source)?;
    ensure!(
        edits.is_empty(),
        "Stale archive recognition links in REDSEA-SPEC.md:\n{}\nRun `cargo update-archive-links` to refresh them.",
        edits
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}

pub fn update(root: &Path) -> Result<usize> {
    let path = root
        .join("REDSEA-SPEC.md")
        .canonicalize()
        .context("locate REDSEA-SPEC.md")?;
    let (spec, source) = read_inputs(root, &path)?;
    let edits = link_edits(&spec, &source)?;
    if edits.is_empty() {
        return Ok(0);
    }

    let mut output = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let mut cursor = 0;
    for edit in &edits {
        // old_url borrows this exact occurrence in spec. Copy the intervening bytes verbatim.
        let start = edit.old_url.as_ptr() as usize - spec.as_ptr() as usize;
        output.write_all(&spec.as_bytes()[cursor..start])?;
        output.write_all(edit.new_url.as_bytes())?;
        cursor = start + edit.old_url.len();
    }
    output.write_all(&spec.as_bytes()[cursor..])?;
    output.flush()?;
    output
        .as_file()
        .set_permissions(fs::metadata(&path)?.permissions())?;
    ensure!(
        fs::read(&path)? == spec.as_bytes(),
        "REDSEA-SPEC.md changed during the update"
    );
    output.persist(&path).context("replace REDSEA-SPEC.md")?;
    Ok(edits.len())
}
