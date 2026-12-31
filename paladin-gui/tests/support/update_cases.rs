use crate::archive_links::{check, update};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

const SPEC: &str = "REDSEA-SPEC.md";
const TESTS: &str = "paladin-gui/src/app/readonly_tests.rs";

fn spec_text() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    fs::read_to_string(root.join(SPEC)).unwrap()
}

fn fixture(spec: &str, source: &str) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let tests = temp.path().join(TESTS);
    fs::create_dir_all(tests.parent().unwrap()).unwrap();
    fs::write(tests, source).unwrap();
    fs::write(temp.path().join(SPEC), spec).unwrap();
    temp
}

#[test]
fn check_reports_only_stale_cells_and_preserves_the_spec() {
    let source = include_str!("../../src/app/readonly_tests.rs");
    let spec = spec_text();
    let temp = fixture(&spec, source);
    let path = temp.path().join(SPEC);
    let mut stale_spec = spec.clone();
    let mut expected = Vec::new();
    for (column, test, stale_line) in [
        (
            "Valid, flag clear",
            "read_only_preview_expands_an_unflagged_single_dot_archive_by_default",
            1,
        ),
        (
            "Valid, flag set",
            "read_only_preview_expands_a_flagged_single_dot_archive_by_default",
            2,
        ),
    ] {
        let declaration = format!("fn {test}(");
        let line = source
            .lines()
            .position(|line| line.starts_with(&declaration))
            .unwrap()
            + 1;
        let correct = format!("{TESTS}#L{line}");
        let stale = format!("{TESTS}#L{stale_line}");
        stale_spec = stale_spec.replace(&format!("]({correct})"), &format!("]({stale})"));
        expected.push(format!(
            "`host.Z` / {column}: found {stale}, expected {correct} for {test}"
        ));
    }

    for (document, is_stale) in [(&spec, false), (&stale_spec, true)] {
        fs::write(&path, document).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        drop(file);

        let result = check(temp.path());
        if is_stale {
            let report = result.unwrap_err().to_string();
            let cells: Vec<_> = report
                .lines()
                .filter(|line| line.contains(": found "))
                .collect();
            assert_eq!(cells, expected);
        } else {
            result.unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), document.as_bytes());
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }
}

#[test]
fn moved_tests_update_only_the_32_table_destinations() {
    let spec = spec_text().replace("\r\n", "\n");
    let start = spec.find("| Filename example |").unwrap();
    let (before, rest) = spec.split_at(start);
    let (table, after) = rest.split_once("\n\n").unwrap();
    let table = table
        .replace('\n', "\r\n")
        .replacen('[', "  [Prévisualisation · ", 1);

    // Moving the entire source down one line gives an independent expected
    // result for every target, including ones with the same visible label.
    let prefix = format!("{TESTS}#L");
    let mut segments = table.split(&prefix);
    let mut expected_table = String::from(segments.next().unwrap());
    let mut count = 0;
    for segment in segments {
        let (number, following) = segment.split_once(')').unwrap();
        let moved = number.parse::<usize>().unwrap() + 1;
        expected_table.push_str(&format!("{prefix}{moved}){following}"));
        count += 1;
    }
    assert_eq!(count, 32);

    // Reuse an actual stale destination elsewhere in the spec. Preserve mixed
    // line endings, padding, non-ASCII label text, and the missing final newline.
    let first_url = table.split_once("](").unwrap().1.split_once(')').unwrap().0;
    let document = |rows: &str| {
        format!("[before]({first_url})\n{before}{rows}\n\n{after}\r\n[after]({first_url})")
    };
    let source = format!("\n{}", include_str!("../../src/app/readonly_tests.rs"));
    let temp = fixture(&document(&table), &source);
    let path = temp.path().join(SPEC);
    let expected = document(&expected_table);

    assert_eq!(update(temp.path()).unwrap(), 32);
    assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
    assert_eq!(update(temp.path()).unwrap(), 0);
    assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
}

#[test]
fn missing_test_leaves_earlier_stale_links_untouched() {
    let spec = spec_text();
    let name = "fn read_only_preview_shows_stored_bytes_and_error_for_a_damaged_flagged_double_dot_lowercase_z(";
    let source = include_str!("../../src/app/readonly_tests.rs");
    assert!(source.contains(name));
    let moved = format!("\n{}", source.replace(name, "fn renamed_test("));
    let temp = fixture(&spec, &moved);

    assert!(update(temp.path()).is_err());
    assert_eq!(fs::read(temp.path().join(SPEC)).unwrap(), spec.as_bytes());
}

#[test]
fn ambiguous_link_cell_leaves_the_spec_untouched() {
    let spec = spec_text();
    let row = spec
        .lines()
        .find(|line| line.contains("| `host..z` |"))
        .unwrap();
    let ambiguous = row.replacen("](", "](other.md) [extra](", 1);
    assert_ne!(row, ambiguous);
    let spec = spec.replacen(row, &ambiguous, 1);
    let source = format!("\n{}", include_str!("../../src/app/readonly_tests.rs"));
    let temp = fixture(&spec, &source);

    assert!(update(temp.path()).is_err());
    assert_eq!(fs::read(temp.path().join(SPEC)).unwrap(), spec.as_bytes());
}
