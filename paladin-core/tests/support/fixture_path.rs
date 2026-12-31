use std::path::{Path, PathBuf};

pub fn required() -> bool {
    std::env::var_os("PALADIN_REQUIRE_ORACLES").as_deref() == Some("1".as_ref())
}

pub fn path(variable: &str, default: &str) -> PathBuf {
    std::env::var_os(variable).map_or_else(|| project_path(default), PathBuf::from)
}

pub fn project_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative)
}

pub fn available(path: &Path, present: bool) -> bool {
    assert!(
        present || !required(),
        "PALADIN_REQUIRE_ORACLES=1 requires fixture {}",
        path.display()
    );
    present
}
