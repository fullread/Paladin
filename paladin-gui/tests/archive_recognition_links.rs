use std::fs;

use anyhow::{Context, Result, ensure};

#[path = "../../tools/archive_links.rs"]
mod archive_links;
#[path = "support/update_cases.rs"]
mod update_cases;

#[test]
fn archive_recognition_table_links_match_gui_tests() -> Result<()> {
    archive_links::check(archive_links::workspace_root())
}

#[test]
fn damaged_single_dot_citation_points_to_its_import_test() -> Result<()> {
    // This citation is in the legend, outside the 32 cells managed by the updater.
    let root = archive_links::workspace_root();
    let path = "paladin-gui/src/app/import_tests.rs";
    let test = "raw_import_of_a_damaged_archive_keeps_its_stored_bytes_inspectable";
    let source = fs::read_to_string(root.join(path))?;
    let tests = archive_links::test_lines(&source, path)?;
    let line = tests
        .get(test)
        .with_context(|| format!("missing #[test] fn {test} in {path}"))?;
    let citation = format!("[Damaged single-dot preview regression]({path}#L{line})");
    let spec = fs::read_to_string(root.join("REDSEA-SPEC.md"))?;
    ensure!(
        spec.contains(&citation),
        "expected {citation} in REDSEA-SPEC.md"
    );
    Ok(())
}

#[test]
fn cargo_packages_include_current_spec_and_license() -> Result<()> {
    let root = archive_links::workspace_root();
    let license = fs::read(root.join("LICENSE"))?;
    let spec = fs::read_to_string(root.join("REDSEA-SPEC.md"))?;
    let prefix = concat!(
        env!("CARGO_PKG_REPOSITORY"),
        "/blob/v",
        env!("CARGO_PKG_VERSION"),
        "/"
    );
    for package in ["paladin-core", "paladin-gui"] {
        let dir = root.join(package);
        let copy = fs::read_to_string(dir.join("REDSEA-SPEC.md"))?;
        // Removing only the release URL must recover the original bytes, including fragments.
        ensure!(
            fs::read(dir.join("LICENSE"))? == license
                && copy.replace(&format!("]({prefix}"), "](") == spec,
            "stale {package} documentation. Run python tools/sync_package_docs.py"
        );
        for part in copy.split("](").skip(1) {
            let (url, _) = part.split_once(')').context("unterminated spec link")?;
            let Some(target) = url.strip_prefix(prefix) else {
                ensure!(
                    url.starts_with('#') || url.contains("://"),
                    "unqualified link in {package}: {url}"
                );
                continue;
            };
            let (file, fragment) = target.split_once('#').unwrap_or((target, ""));
            let path = root.join(file);
            ensure!(path.is_file(), "missing source file for {url}");
            if let Some(number) = fragment.strip_prefix('L') {
                let line = number.parse::<usize>()?;
                let count = fs::read_to_string(path)?.lines().count();
                ensure!((1..=count).contains(&line), "line out of range in {url}");
            }
        }
    }
    Ok(())
}
