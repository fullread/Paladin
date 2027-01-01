use std::fs;
use std::path::{Path, PathBuf};

pub fn fixture(work: &Path, nested_filename: &str) -> PathBuf {
    let folder = work.join("source");
    fs::create_dir(&folder).unwrap();
    fs::create_dir_all(folder.join("My Folder/Empty")).unwrap();
    fs::write(
        folder.join("My Folder").join(nested_filename),
        b"\x00first\xff",
    )
    .unwrap();
    fs::write(folder.join("My Folder/empty.bin"), []).unwrap();
    // Fill more than one directory block and generate colliding 8.3 aliases.
    for n in 0..80u8 {
        fs::write(folder.join(format!("Archive note {n:02}.txt")), [n]).unwrap();
    }
    folder
}
