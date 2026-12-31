use anyhow::Result;

#[path = "../../tools/archive_links.rs"]
mod archive_links;
#[path = "support/update_cases.rs"]
mod update_cases;

#[test]
fn archive_recognition_table_links_match_gui_tests() -> Result<()> {
    archive_links::check(archive_links::workspace_root())
}

#[test]
fn cargo_packages_include_current_spec_and_license() -> Result<()> {
    let root = archive_links::workspace_root();
    for name in ["REDSEA-SPEC.md", "LICENSE"] {
        let canonical = std::fs::read(root.join(name))?;
        for package in ["paladin-core", "paladin-gui"] {
            let copy = std::fs::read(root.join(package).join(name))?;
            anyhow::ensure!(
                copy == canonical,
                "{package}/{name} differs from {name}. Run python tools/sync_package_docs.py"
            );
        }
    }
    Ok(())
}
