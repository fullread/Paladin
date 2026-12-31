#[path = "fixture_path.rs"]
pub mod fixture_path;

const DISTRIBUTION: &str = "Tos_distro_2017.11.20_19-52.iso";

pub fn path(try_local_if_optional: bool) -> Option<std::path::PathBuf> {
    let iso = fixture_path::path("PALADIN_ISO", DISTRIBUTION);
    if fixture_path::available(&iso, iso.is_file()) {
        return Some(iso);
    }
    // Optional reader tests can fall back to the workspace copy if the
    // override does not exist. Required runs reject it in available().
    if try_local_if_optional {
        let local = fixture_path::project_path(DISTRIBUTION);
        return local.is_file().then_some(local);
    }
    None
}
