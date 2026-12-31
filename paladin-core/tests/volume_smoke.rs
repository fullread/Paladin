//! Library smoke test for a sequence of operations on one in-memory volume.
//! It creates files from byte slices, creates a directory and a nested file,
//! deletes a file, and reuses its name. Lookups use the same mount throughout.
//!
//! The GUI uses `import_host_file_in` for host files. In
//! `paladin-gui/src/app/import_tests.rs`, the regression
//! `host_import_refuses_oversized_sources_in_the_dialog_and_drop_before_growth_commits`
//! exercises both the Create button and a dropped file.

use paladin_core::{RedSeaFormatter, RedSeaImage};
use std::io::Cursor;

#[test]
fn create_read_delete_and_reuse_a_name_on_one_mount() {
    // 64-sector scratch volume (32 KiB). Enough for a dozen small
    // files with room to grow the root.
    let mut buf = vec![0u8; 64 * 512];
    {
        let mut cur = Cursor::new(&mut buf);
        RedSeaFormatter::format(&mut cur, 64, 0, 0).expect("format");
    }

    let mut img = RedSeaImage::mount(Cursor::new(buf), 0).expect("mount");

    // Create three files from byte slices.
    img.add_file(b"README.TXT", b"Hello from Paladin.\n")
        .expect("add 1");
    img.add_file(b"notes.md", b"# notes\n").expect("add 2");
    img.add_file(b"script.HC", b"// HolyC stub\n")
        .expect("add 3");

    // Stat through the same handle (verifies read-after-write).
    assert!(img.stat("/README.TXT").is_ok());
    assert!(img.stat("/notes.md").is_ok());
    assert_eq!(img.open("/script.HC").unwrap(), b"// HolyC stub\n");

    // Check that nested file creation works through the same mount.
    let proj_clus = img.mkdir(b"Projects").expect("mkdir");
    img.add_file_in(proj_clus, b"Paladin.HC", b"#include \"Lib\"\n")
        .expect("add in subdir");
    assert_eq!(
        img.open("/Projects/Paladin.HC").unwrap(),
        b"#include \"Lib\"\n"
    );

    // A regular lookup must skip the deleted record.
    img.delete(b"notes.md").expect("delete");
    assert!(
        img.stat("/notes.md").is_err(),
        "deleted record is still visible"
    );
    // The remaining files still resolve, including the nested file.
    assert!(img.stat("/README.TXT").is_ok());
    assert!(img.stat("/script.HC").is_ok());
    assert!(img.stat("/Projects/Paladin.HC").is_ok());

    // The deleted entry's name is available for a new live file.
    img.add_file(b"notes.md", b"# new notes\n")
        .expect("re-add over tombstone allowed");
    assert_eq!(img.open("/notes.md").unwrap(), b"# new notes\n");
}
