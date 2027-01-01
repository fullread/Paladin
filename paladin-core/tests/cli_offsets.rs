//! Exercise image selection through the CLI's argument and output paths.

#[path = "support/legacy_filename.rs"]
mod legacy_filename;

use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use paladin_core::{DIR_ENTRY_SIZE, DirEntry, RedSeaFormatter, RedSeaImage};

// On Unix a concurrent test's child can inherit the editor descriptor until
// exec. Let CLI calls overlap, but close editors between calls so that the
// next assertion observes the last close without retries or an explicit unlock.
#[cfg(unix)]
static CLI_CALLS: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn drop_editor<T>(editor: T) {
    #[cfg(unix)]
    let _guard = CLI_CALLS.write().unwrap();
    drop(editor);
}

struct TestImage(PathBuf);

impl TestImage {
    fn new(volumes: &[(u64, u16, &[u8])]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "paladin-cli-offsets-{}-{}.img",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = File::create_new(&path).unwrap();
        let image = Self(path);
        let end = volumes
            .iter()
            .map(|(offset, sectors, _)| offset + u64::from(*sectors) * 512)
            .max()
            .unwrap_or(0);
        file.set_len(end).unwrap();
        for &(offset, sectors, data) in volumes {
            // Volume-internal sector numbers need not match their location in this file.
            RedSeaFormatter::format(&mut file, i64::from(sectors), 88, offset).unwrap();
            let mut volume = RedSeaImage::mount(&mut file, offset).unwrap();
            volume.add_file(b"marker", data).unwrap();
        }
        image
    }

    fn cat(&self, flags: &[&str]) -> Output {
        self.run(flags, &["cat", "/marker"])
    }

    fn writable_volume(&self, offset: u64) -> RedSeaImage<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .open(&self.0)
            .unwrap();
        RedSeaImage::mount(file, offset).unwrap()
    }

    fn json(&self, flags: &[&str], command: &str) -> serde_json::Value {
        parse_json_output(self.run(flags, &[command, "--json"]))
    }

    fn run(&self, flags: &[&str], command: &[&str]) -> Output {
        #[cfg(unix)]
        let _guard = CLI_CALLS.read().unwrap();
        Command::new(env!("CARGO_BIN_EXE_paladinfs"))
            .arg("--image")
            .arg(&self.0)
            .args(flags)
            .args(command)
            .output()
            .unwrap()
    }
}

impl Drop for TestImage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn assert_payload(output: &Output, expected: &[u8]) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, expected);
    assert!(output.stderr.is_empty());
}

fn parse_json_output(output: Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).expect("--json must emit one JSON document")
}

fn set_entry_datetime(volume: &mut RedSeaImage<File>, parent: i64, name: &[u8], date: [u8; 8]) {
    let first = volume.read_sectors(parent, 1).unwrap();
    let size = usize::try_from(DirEntry::parse(&first).unwrap().size).unwrap();
    let mut body = volume
        .read_sectors(parent, size.div_ceil(paladin_core::SECTOR_SIZE))
        .unwrap();
    let (slots, _) = body.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == name)
        .unwrap();
    slot[56..64].copy_from_slice(&date);
    volume.write_sectors(parent, &body).unwrap();
}

#[test]
fn autodetects_a_single_nonzero_offset_without_polluting_binary_stdout() {
    let data = b"\0\xff\n";
    let image = TestImage::new(&[(1536, 8, data)]);
    assert_payload(&image.cat(&[]), data);

    // An explicit zero is an instruction to mount the start of the file.
    let wrong = image.cat(&["--offset", "0"]);
    assert!(!wrong.status.success());
    assert!(wrong.stdout.is_empty());
}

#[test]
fn image_conversion_prints_the_new_path_and_round_trips_a_nested_file() {
    let image = TestImage::new(&[(1536, 32, b"root data")]);
    let data = b"\xFF\0a line of text\n".repeat(64);
    {
        let mut volume = image.writable_volume(1536);
        let parent = volume.mkdir(b"My folder").unwrap();
        volume.add_file_in(parent, b"marker", &data).unwrap();
    }

    let converted = image.run(&[], &["compress", "My folder//marker"]);
    assert_payload(&converted, b"/My folder/marker..Z\n");
    let archive = std::str::from_utf8(&converted.stdout)
        .unwrap()
        .strip_suffix('\n')
        .unwrap();
    let stored = image.run(&[], &["cat", archive]);
    assert!(stored.status.success());
    assert_eq!(
        paladin_core::compression::decompress(&stored.stdout).unwrap(),
        data
    );
    let stat = parse_json_output(image.run(&[], &["stat", archive, "--json"]));
    assert_ne!(stat["attr"].as_u64().unwrap() & 0x0400, 0);
    assert!(
        !image
            .run(&[], &["stat", "/My folder/marker"])
            .status
            .success()
    );

    assert_payload(
        &image.run(&[], &["decompress", archive]),
        b"/My folder/marker\n",
    );
    assert_payload(&image.run(&[], &["cat", "/My folder/marker"]), &data);
    assert_payload(&image.cat(&[]), b"root data");
    assert!(!image.run(&[], &["stat", archive]).status.success());
}

#[test]
fn image_conversion_json_reports_canonical_paths_and_actual_stored_byte_counts() {
    let image = TestImage::new(&[(1536, 32, b"root data")]);
    let plain = b"repeated binary data\0\xff".repeat(64);
    let original = "/My\"folder/note~1.TXT";
    let result = "/My\"folder/note~1.TXT.Z";
    {
        let mut volume = image.writable_volume(1536);
        let dir = volume.mkdir(b"My folder").unwrap();
        volume.add_file_in(dir, b"note~1.TXT", &plain).unwrap();
        // A legacy ancestor tests JSON quoting while the new filename is native.
        for clus in [volume.boot().root_clus, dir] {
            legacy_filename::patch(&mut volume, clus, b"My folder", b"My\"folder");
        }
    }

    let compression = image.run(&[], &["compress", "--json", "My\"folder//note~1.TXT/"]);
    assert!(compression.stdout.ends_with(b"\n"));
    let report = parse_json_output(compression);
    let archive = image.writable_volume(1536).open(result).unwrap();
    assert!(archive.len() < plain.len());
    assert_eq!(
        report,
        serde_json::json!({
            "original_path": original,
            "resulting_path": result,
            "stored_size_before": plain.len(),
            "stored_size_after": archive.len(),
        })
    );

    let path = report["resulting_path"].as_str().unwrap();
    let expansion = parse_json_output(image.run(&[], &["decompress", path, "--json"]));
    assert_eq!(
        expansion,
        serde_json::json!({
            "original_path": result,
            "resulting_path": original,
            "stored_size_before": archive.len(),
            "stored_size_after": plain.len(),
        })
    );
    assert_eq!(image.writable_volume(1536).open(original).unwrap(), plain);
}

#[test]
fn image_conversion_replaces_the_member_with_the_selected_range() {
    let plain = b"binary line\0\xff\n".repeat(160);
    let packed = paladin_core::compression::compress(&plain).unwrap();
    let timestamp = [1, 2, 3, 4, 5, 6, 7, 8];
    for (command, source, target, stored) in [
        ("compress", "sample.TXT", "sample.TXT.Z", plain.as_slice()),
        (
            "decompress",
            "sample.TXT.Z",
            "sample.TXT",
            packed.as_slice(),
        ),
    ] {
        for (flags, expected) in [
            (&["--max-bytes", "23"][..], &plain[..23]),
            (&["--skip-bytes", "519"][..], &plain[519..]),
            (
                &["--max-bytes", "9", "--skip-bytes", "511"][..],
                &plain[511..520],
            ),
            (
                &["--skip-bytes", "1", "--max-bytes", "18446744073709551615"][..],
                &plain[1..],
            ),
            (&["--max-bytes", "0"][..], &plain[..0]),
            (&["--skip-bytes", "18446744073709551615"][..], &plain[..0]),
        ] {
            let image = TestImage::new(&[(1536, 32, b"unrelated")]);
            {
                let mut volume = image.writable_volume(1536);
                let root = volume.boot().root_clus;
                volume.add_file(source.as_bytes(), stored).unwrap();
                set_entry_datetime(&mut volume, root, source.as_bytes(), timestamp);
            }
            let mut args = vec![command, "--json"];
            args.extend_from_slice(flags);
            args.push(source);
            let report = parse_json_output(image.run(&[], &args));
            let mut volume = image.writable_volume(1536);
            let result = volume.open(target).unwrap();
            let meta = volume.stat(target).unwrap();
            assert_eq!(meta.datetime, timestamp, "{args:?}");
            assert_eq!(meta.is_archive(), command == "compress", "{args:?}");
            assert!(volume.stat(source).is_err());
            assert_eq!(volume.open("/marker").unwrap(), b"unrelated");
            assert_eq!(
                report,
                serde_json::json!({
                    "original_path": format!("/{source}"),
                    "resulting_path": format!("/{target}"),
                    "stored_size_before": stored.len(),
                    "stored_size_after": result.len(),
                }),
                "{args:?}"
            );
            if command == "compress" {
                assert_eq!(
                    paladin_core::compression::decompress(&result).unwrap(),
                    expected,
                    "{args:?}"
                );
                if expected.is_empty() {
                    assert_eq!(result.len(), 17);
                }
            } else {
                assert_eq!(result, expected, "{args:?}");
            }
        }
    }
}

#[test]
fn ranged_image_decompression_fits_when_the_full_expansion_exceeds_the_volume() {
    let plain = b"range through a compressible file\n".repeat(4096);
    let packed = paladin_core::compression::compress(&plain).unwrap();
    let sectors = u16::try_from(packed.len().div_ceil(512) + 12).unwrap();
    assert!(plain.len() > usize::from(sectors) * 512);
    let image = TestImage::new(&[(0, sectors, b"other")]);
    image
        .writable_volume(0)
        .add_file(b"Large.TXT.Z", &packed)
        .unwrap();

    let before = fs::read(&image.0).unwrap();
    let full = image.run(&[], &["decompress", "/Large.TXT.Z"]);
    assert!(!full.status.success());
    assert_eq!(fs::read(&image.0).unwrap(), before);

    assert_payload(
        &image.run(
            &[],
            &[
                "decompress",
                "--skip-bytes",
                "65531",
                "Large.TXT.Z",
                "--max-bytes",
                "12",
            ],
        ),
        b"/Large.TXT\n",
    );
    assert_eq!(
        image.writable_volume(0).open("/Large.TXT").unwrap(),
        &plain[65531..65543]
    );
}

#[test]
fn image_conversion_json_reports_an_unchanged_name_and_zero_byte_result() {
    let image = TestImage::new(&[(0, 16, b"other data")]);
    {
        let mut volume = image.writable_volume(0);
        let archive = paladin_core::compression::compress(b"").unwrap();
        volume.add_file(b"Empty.TXT.Z", &archive).unwrap();
        volume.rename_place(b"Empty.TXT.Z", b"--json").unwrap();
    }
    let before = fs::read(&image.0).unwrap();
    let missing_path = image.run(&[], &["decompress", "--json"]);
    assert!(!missing_path.status.success());
    assert!(missing_path.stdout.is_empty());
    assert!(!missing_path.stderr.is_empty());
    assert_eq!(fs::read(&image.0).unwrap(), before);

    let report = parse_json_output(image.run(&[], &["decompress", "--json", "/--json"]));
    assert_eq!(
        report,
        serde_json::json!({
            "original_path": "/--json",
            "resulting_path": "/--json",
            "stored_size_before": 17,
            "stored_size_after": 0,
        })
    );
    assert_payload(&image.run(&[], &["cat", "/--json"]), b"");
}

#[test]
fn image_conversion_changes_only_the_selected_volume() {
    let image = TestImage::new(&[(0, 8, b"first"), (0x2000, 8, b"second")]);
    let before = fs::read(&image.0).unwrap();
    let ambiguous = image.run(&[], &["compress", "/marker"]);
    assert!(!ambiguous.status.success());
    assert!(ambiguous.stdout.is_empty());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("--offset"));
    assert_eq!(fs::read(&image.0).unwrap(), before);

    let second = &["--offset", "0x2000"];
    assert_payload(
        &image.run(second, &["compress", "/marker"]),
        b"/marker..Z\n",
    );
    assert_eq!(fs::read(&image.0).unwrap()[..0x2000], before[..0x2000]);
    assert_payload(
        &image.run(second, &["cat", "/marker..Z", "--decompress"]),
        b"second",
    );
    assert_payload(
        &image.run(second, &["decompress", "/marker..Z"]),
        b"/marker\n",
    );
    assert_payload(&image.cat(second), b"second");
    assert_eq!(fs::read(&image.0).unwrap()[..0x2000], before[..0x2000]);
}

#[test]
fn rejected_image_conversions_report_errors_and_preserve_all_bytes() {
    let image = TestImage::new(&[(0, 32, b"plain")]);
    {
        let mut volume = image.writable_volume(0);
        volume
            .add_file(
                b"marker..Z",
                &paladin_core::compression::compress(b"other").unwrap(),
            )
            .unwrap();
        volume.add_file(b"candidate", b"can be converted").unwrap();
        volume.add_file(b"Bad.Z", b"damaged archive").unwrap();
        let mut damaged = paladin_core::compression::compress(&[b'x'; 4096]).unwrap();
        damaged.pop();
        let stored_size = i64::try_from(damaged.len()).unwrap();
        damaged[..8].copy_from_slice(&stored_size.to_le_bytes());
        volume.add_file(b"Tail.TXT.Z", &damaged).unwrap();
        volume.mkdir(b"Folder").unwrap();
        volume.add_file(b"Gone", b"old").unwrap();
        volume.delete(b"Gone").unwrap();
    }
    let before = fs::read(&image.0).unwrap();
    for command in [
        &["compress"][..],
        &["decompress", "/marker..Z", "extra"],
        &["compress", "/marker"],
        &["decompress", "/marker..Z"],
        &["decompress", "/marker"],
        &["decompress", "/Bad.Z"],
        &["decompress", "/Bad.Z", "--json"],
        &["compress", "--json", "/marker"],
        &["decompress", "--json", "--json"],
        &["compress", "/candidate", "--json", "--json"],
        &["compress", "/candidate", "--skip-bytes"],
        &["compress", "/candidate", "--skip-bytes", "-1"],
        &[
            "compress",
            "/candidate",
            "--max-bytes",
            "18446744073709551616",
        ],
        &[
            "compress",
            "--skip-bytes",
            "0",
            "/candidate",
            "--skip-bytes",
            "1",
        ],
        &[
            "compress",
            "/candidate",
            "--max-bytes",
            "0",
            "--max-bytes",
            "2",
        ],
        &["compress", "/marker", "--max-bytes", "0", "--json"],
        &["decompress", "/marker..Z", "--skip-bytes", "42", "--json"],
        &[
            "decompress",
            "/Tail.TXT.Z",
            "--skip-bytes",
            "4092",
            "--max-bytes",
            "4",
            "--json",
        ],
        &["decompress", "--json", "/marker..Z", "/other"],
        &["compress", "/Folder"],
        &["compress", "/Folder/../marker"],
        &["compress", "/Gone"],
        &["compress", "/"],
    ] {
        let result = image.run(&[], command);
        assert!(!result.status.success(), "{command:?} succeeded");
        assert!(result.stdout.is_empty(), "{command:?}");
        assert!(!result.stderr.is_empty(), "{command:?}");
        assert_eq!(
            fs::read(&image.0).unwrap(),
            before,
            "{command:?} modified image"
        );
    }
    // Only the final code is truncated. A range ending earlier can still be saved.
    assert_payload(
        &image.run(
            &[],
            &[
                "decompress",
                "/Tail.TXT.Z",
                "--skip-bytes",
                "7",
                "--max-bytes",
                "3",
            ],
        ),
        b"/Tail.TXT\n",
    );
    assert_payload(&image.run(&[], &["cat", "/Tail.TXT"]), b"xxx");
}

#[test]
fn image_conversion_respects_other_writers_and_releases_the_lock() {
    let image = TestImage::new(&[(0, 16, b"data")]);
    let before = fs::read(&image.0).unwrap();
    let handle = paladin_core::open_image_for_edit(&image.0).unwrap();
    assert!(image.run(&[], &["ls", "/"]).status.success());
    let busy = image.run(&[], &["compress", "/marker"]);
    assert!(!busy.status.success());
    assert!(busy.stdout.is_empty());
    assert!(String::from_utf8_lossy(&busy.stderr).contains("already in use"));
    drop_editor(handle);
    assert_eq!(fs::read(&image.0).unwrap(), before);
    assert_payload(&image.run(&[], &["compress", "/marker"]), b"/marker..Z\n");
    assert_payload(&image.run(&[], &["decompress", "/marker..Z"]), b"/marker\n");
}

#[test]
fn image_inspection_still_works_without_write_permission() {
    let image = TestImage::new(&[(0, 16, b"readable")]);
    let original = fs::metadata(&image.0).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&image.0, read_only).unwrap();
    let read = image.cat(&[]);
    // A privileged Unix user can still open a mode-0444 file for writing.
    let rejected = File::options()
        .write(true)
        .open(&image.0)
        .is_err()
        .then(|| image.run(&[], &["compress", "/marker"]));
    fs::set_permissions(&image.0, original).unwrap();
    assert_payload(&read, b"readable");
    if let Some(result) = rejected {
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!result.stderr.is_empty());
    }
    assert_payload(&image.cat(&[]), b"readable");
}

#[test]
fn extract_refuses_the_image_and_its_hard_links() {
    let image = TestImage::new(&[(512, 8, b"payload")]);
    let before = fs::read(&image.0).unwrap();
    let dir = tempfile::tempdir_in(image.0.parent().unwrap()).unwrap();
    let alias = dir.path().join("alias.img");
    fs::hard_link(&image.0, &alias).unwrap();
    for target in [&image.0, &alias] {
        let output = image.run(&[], &["extract", "/marker", target.to_str().unwrap()]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("input image"));
        assert_eq!(fs::read(target).unwrap(), before);
    }
}

#[test]
fn extract_creates_and_replaces_output_only_after_reading_the_member() {
    let image = TestImage::new(&[(0, 8, b"payload")]);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("member");
    let extract = |src| image.run(&[], &["extract", src, target.to_str().unwrap()]);
    assert!(extract("/marker").status.success());
    assert_eq!(fs::read(&target).unwrap(), b"payload");
    fs::write(&target, b"previous contents").unwrap();
    assert!(!extract("/missing").status.success());
    assert_eq!(fs::read(&target).unwrap(), b"previous contents");
    assert!(extract("/marker").status.success());
    assert_eq!(fs::read(&target).unwrap(), b"payload");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn extract_cannot_replace_another_sessions_mounted_image() {
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::path::Path;

    let source = TestImage::new(&[(0, 16, b"exported bytes")]);
    let target = TestImage::new(&[(0, 16, b"mounted bytes")]);
    let original = fs::read(&target.0).unwrap();
    let file = paladin_core::open_image_for_edit(&target.0).unwrap();
    let identity = file.metadata().unwrap();
    let mut mounted = RedSeaImage::mount(file, 0).unwrap();

    let aliases = tempfile::tempdir().unwrap();
    let hard_link = aliases.path().join("hard-link");
    let sym_link = aliases.path().join("symlink");
    fs::hard_link(&target.0, &hard_link).unwrap();
    symlink(&target.0, &sym_link).unwrap();
    let extract = |path: &Path| source.run(&[], &["extract", "/marker", path.to_str().unwrap()]);
    for path in [&target.0, &hard_link, &sym_link] {
        let result = extract(path);
        assert!(
            !result.status.success(),
            "export replaced {}",
            path.display()
        );
        assert!(result.stdout.is_empty());
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(message.contains("already in use"), "{message}");
        let current = fs::metadata(path).unwrap();
        assert_eq!(
            (current.dev(), current.ino()),
            (identity.dev(), identity.ino())
        );
        assert_eq!(fs::read(path).unwrap(), original);
    }

    // A subsequent reader can see the editing session's writes at the original path.
    mounted.add_file(b"later", b"still mounted").unwrap();
    drop_editor(mounted);
    assert_payload(&target.run(&[], &["cat", "/later"]), b"still mounted");

    let result = extract(&target.0);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(&target.0).unwrap(), b"exported bytes");
}

#[cfg(any(unix, windows))]
#[test]
fn extract_follows_output_links_even_when_the_target_is_new() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;
    let image = TestImage::new(&[(0, 8, b"payload")]);
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("linked-output");
    let target = dir.path().join("member");
    let created = symlink("member", &link);
    #[cfg(windows)]
    if created
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(1314))
    {
        eprintln!("Windows symlink creation privilege unavailable");
        return;
    }
    created.unwrap();
    for _ in 0..2 {
        let output = image.run(&[], &["extract", "/marker", link.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&target).unwrap(), b"payload");
    }
}

#[test]
fn ambiguous_image_lists_each_byte_offset_then_accepts_either_choice() {
    let image = TestImage::new(&[(0, 8, b"first"), (0x2000, 8, b"second")]);
    let ambiguous = image.cat(&[]);
    assert!(!ambiguous.status.success());
    assert!(ambiguous.stdout.is_empty());
    let message = String::from_utf8_lossy(&ambiguous.stderr).to_ascii_lowercase();
    for text in ["--offset", "0x0", "0x2000"] {
        assert!(message.contains(text), "missing {text} in {message}");
    }
    assert_payload(&image.cat(&["--offset", "0"]), b"first");
    assert_payload(&image.cat(&["--offset", "0x2000"]), b"second");
}

#[test]
fn no_match_reports_a_manual_fallback_that_accepts_unaligned_offsets() {
    let image = TestImage::new(&[(37, 8, b"unaligned")]);
    let missing = image.cat(&[]);
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    let message = String::from_utf8_lossy(&missing.stderr).to_ascii_lowercase();
    assert!(
        message.contains("redsea") && message.contains("--offset"),
        "{message}"
    );
    assert_payload(&image.cat(&["--offset", "37"]), b"unaligned");
}

#[test]
fn volumes_lists_physical_offsets_and_byte_sizes_in_disk_order() {
    let image = TestImage::new(&[(0xB000, 19, b"second"), (0x200, 8, b"first")]);
    let output = image.run(&[], &["volumes"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let listing = std::str::from_utf8(&output.stdout).unwrap();
    let mut lines = listing.lines();
    assert_eq!(
        lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
        ["OFFSET", "(bytes)", "SIZE", "(bytes)", "BOOT", "STATUS"]
    );
    let rows: Vec<_> = lines
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .collect();
    assert_eq!(
        rows,
        [
            ["0x200", "4096", "Not", "bootable"],
            ["0xB000", "9728", "Not", "bootable"]
        ]
    );
}

#[test]
fn volumes_with_no_matches_succeeds_with_only_the_header() {
    let output = TestImage::new(&[]).run(&[], &["volumes"]);
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        std::str::from_utf8(&output.stdout)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["OFFSET", "(bytes)", "SIZE", "(bytes)", "BOOT", "STATUS"]
    );
}

#[test]
fn volumes_json_returns_physical_byte_offsets_and_sizes_in_disk_order() {
    let image = TestImage::new(&[(0xB000, 19, b"second"), (0x200, 8, b"first")]);
    let detail = paladin_core::verify::BootStatus::NoLoader.detail();
    assert_eq!(
        image.json(&[], "volumes"),
        serde_json::json!([
            {"offset": 512, "size": 4096, "boot_status": "not_bootable", "boot_detail": detail},
            {"offset": 45056, "size": 9728, "boot_status": "not_bootable", "boot_detail": detail}
        ])
    );
}

#[test]
fn volumes_json_returns_arrays_for_zero_and_one_match() {
    assert_eq!(
        TestImage::new(&[]).json(&[], "volumes"),
        serde_json::json!([])
    );
    let image = TestImage::new(&[(0, 8, b"only")]);
    assert_eq!(
        image.json(&[], "volumes"),
        serde_json::json!([{
            "offset": 0, "size": 4096, "boot_status": "not_bootable",
            "boot_detail": paladin_core::verify::BootStatus::NoLoader.detail()
        }])
    );
}

#[test]
fn volumes_reports_unknown_per_volume_and_keeps_offsets_during_an_edit() {
    let image = TestImage::new(&[(512, 8, b"first"), (0x2000, 19, b"second")]);
    let mut bytes = fs::read(&image.0).unwrap();
    bytes[512] = 0xeb; // Unrecognized jump in just the first volume.
    fs::write(&image.0, &bytes).unwrap();

    let before = image.json(&[], "volumes");
    assert_eq!(before[0]["boot_status"], "unknown");
    assert!(
        before[0]["boot_detail"]
            .as_str()
            .unwrap()
            .contains("unrecognized")
    );
    assert_eq!(before[1]["boot_status"], "not_bootable");
    let text = image.run(&[], &["volumes"]);
    assert!(text.status.success() && text.stderr.is_empty());
    let listing = std::str::from_utf8(&text.stdout).unwrap();
    assert!(listing.lines().nth(1).unwrap().ends_with("Unknown"));

    let editor = paladin_core::open_image_for_edit(&image.0).unwrap();
    let busy = image.json(&[], "volumes");
    let rows = busy.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["offset"], before[i]["offset"]);
        assert_eq!(row["size"], before[i]["size"]);
        assert_eq!(row["boot_status"], "unknown");
        assert!(
            row["boot_detail"]
                .as_str()
                .unwrap()
                .contains("open for editing")
        );
    }
    drop_editor(editor);
    assert_eq!(image.json(&[], "volumes"), before);
    assert_eq!(fs::read(&image.0).unwrap(), bytes);
}

#[test]
fn volumes_rejects_a_mount_offset_and_extra_arguments() {
    let image = TestImage::new(&[(0, 8, b"file")]);
    for output in [
        image.run(&["--offset", "0"], &["volumes"]),
        image.run(&[], &["volumes", "/"]),
        image.run(&["--offset", "0"], &["volumes", "--json"]),
        image.run(&[], &["volumes", "--json", "/"]),
    ] {
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            std::str::from_utf8(&output.stderr)
                .unwrap()
                .contains("volumes")
        );
    }
}

#[test]
fn info_json_reads_the_autodetected_boot_sector() {
    let image = TestImage::new(&[(1536, 8, b"only")]);
    let mut bytes = fs::read(&image.0).unwrap();
    // Exercise an opaque ID with its high bit set and more than 53 significant bits.
    bytes[1536 + 40..1536 + 48].copy_from_slice(&0xfedc_ba98_7654_3211_u64.to_le_bytes());
    fs::write(&image.0, bytes).unwrap();
    let info = image.json(&[], "info");
    assert_eq!(info["drv_offset"], 88);
    assert_eq!(info["sects"], 8);
    assert_eq!(info["size_bytes"], 4096);
    assert_eq!(info["root_clus"], 90);
    assert_eq!(info["bitmap_sects"], 1);
    assert_eq!(info["data_area"], 90);
    assert_eq!(info["volume_end"], 96);
    assert_eq!(info["unique_id"], "0xfedcba9876543211");
    assert_eq!(info["boot_status"], "not_bootable");
    assert_eq!(
        info["boot_detail"],
        "No TempleOS boot loader found for this volume."
    );

    assert_payload(
        &image.run(&[], &["info"]),
        concat!(
            "drv_offset    = 88\n",
            "sects         = 8  (4096 bytes)\n",
            "root_clus     = 90\n",
            "bitmap_sects  = 1\n",
            "data_area     = 90\n",
            "volume_end    = 96\n",
            "unique_id     = 0xfedcba9876543211\n",
            "boot_status   = Not bootable\n",
            "boot_detail   = No TempleOS boot loader found for this volume.\n"
        )
        .as_bytes(),
    );
}

#[test]
fn info_keeps_the_boot_fields_when_the_loader_is_unrecognized() {
    let image = TestImage::new(&[(512, 8, b"file")]);
    let mut bytes = fs::read(&image.0).unwrap();
    bytes[512] = 0xeb;
    fs::write(&image.0, &bytes).unwrap();

    let info = image.json(&[], "info");
    assert_eq!(info["sects"], 8);
    assert_eq!(info["boot_status"], "unknown");
    assert!(
        info["boot_detail"]
            .as_str()
            .unwrap()
            .contains("unrecognized")
    );
    let text = image.run(&[], &["info"]);
    assert!(text.status.success() && text.stderr.is_empty());
    assert!(String::from_utf8_lossy(&text.stdout).contains("boot_status   = Unknown\n"));
    assert_eq!(fs::read(&image.0).unwrap(), bytes);
}

#[test]
fn info_skips_the_boot_check_while_an_editor_holds_the_image() {
    let image = TestImage::new(&[(512, 8, b"file")]);
    let before = image.json(&[], "info");
    let editor = paladin_core::open_image_for_edit(&image.0).unwrap();
    for flags in [&[][..], &["--offset", "512"][..]] {
        let info = image.json(flags, "info");
        assert_eq!(info["unique_id"], before["unique_id"]);
        assert_eq!(info["boot_status"], "unknown");
        assert!(
            info["boot_detail"]
                .as_str()
                .unwrap()
                .contains("open for editing")
        );
    }
    drop_editor(editor);
    assert_eq!(image.json(&[], "info"), before);
}

#[test]
fn info_json_reports_selection_errors_on_stderr_and_honors_offset() {
    let image = TestImage::new(&[(0, 8, b"first"), (0x2000, 19, b"second")]);
    let empty = TestImage::new(&[]);
    for image_to_scan in [&image, &empty] {
        let failed = image_to_scan.run(&[], &["info", "--json"]);
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("--offset"));
    }
    let info = image.json(&["--offset", "0x2000"], "info");
    assert_eq!(info["sects"], 19);
    assert_eq!(info["size_bytes"], 9728);
    assert_eq!(info["volume_end"], 107);
}

#[test]
fn info_json_keeps_the_exact_byte_size_when_it_exceeds_i64() {
    let image = TestImage::new(&[(0, 8, b"marker")]);
    let mut bytes = fs::read(&image.0).unwrap();
    // An explicit offset permits inspection of a boot sector on its own.
    let sectors = (1_i64 << 54) + 1;
    let bitmap = (sectors + 4095) / 4096;
    let root = 88 + 1 + bitmap;
    bytes[16..24].copy_from_slice(&sectors.to_le_bytes());
    bytes[24..32].copy_from_slice(&root.to_le_bytes());
    bytes[32..40].copy_from_slice(&bitmap.to_le_bytes());
    fs::write(&image.0, &bytes[..512]).unwrap();

    let info = image.json(&["--offset", "0"], "info");
    assert_eq!(info["sects"], sectors);
    assert_eq!(info["size_bytes"].as_u64(), Some((1_u64 << 63) + 512));
}

#[test]
fn ls_lists_live_inclusive_and_deleted_only_directory_metadata() {
    let image = TestImage::new(&[(1536, 30, b"text")]);
    let mut volume = image.writable_volume(1536);
    let dir = volume.mkdir(b"Old").unwrap();
    let name = b"z\xff\"\\\n\t\x01";
    volume.add_file_in(dir, b"fixture", b"data").unwrap();
    let empty = volume.mkdir_in(dir, b"Empty").unwrap();
    let gone = b"gone\xff";
    volume.add_file_in(dir, gone, b"removed").unwrap();
    volume.delete_in(dir, gone).unwrap();
    // The old directory entry still references Folder's cluster.
    volume.rename(b"Old", b"Folder").unwrap();

    // Emulate an existing name containing non-native bytes, a reserved
    // attribute bit, and a nonzero CDate without authoring that name.
    let attrs = 0x8c21_u16;
    let date = [0xd1, 2, 3, 4, 5, 6, 7, 0xde];
    let mut sector = volume.read_sectors(dir, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == b"fixture")
        .unwrap();
    let file_clus = DirEntry::parse(slot).unwrap().clus;
    slot[..2].copy_from_slice(&attrs.to_le_bytes());
    slot[2..2 + name.len()].copy_from_slice(name);
    slot[56..64].copy_from_slice(&date);
    volume.write_sectors(dir, &sector).unwrap();
    let deleted = volume
        .read_dir(dir)
        .unwrap()
        .into_iter()
        .find(|e| e.name == gone)
        .unwrap();
    drop(volume);

    assert_payload(
        &image.run(&[], &["ls"]),
        b"- -----A---C-          4 marker\nd ----D----C-        512 Folder\n",
    );
    assert_payload(
        &image.run(&[], &["ls", "--include-deleted"]),
        b"- -----A---C-          4 marker\nd ----D-X--C-        512 Old\nd ----D----C-        512 Folder\n",
    );
    let root = image.json(&[], "ls");
    let rows = root.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "marker");
    assert_eq!(rows[1]["name"], "Folder");
    assert_eq!(rows[1]["kind"], "directory");
    assert_eq!(rows[1]["clus"], dir);

    let listing = parse_json_output(image.run(&[], &["ls", "/Folder", "--json"]));
    assert_eq!(
        listing,
        serde_json::json!([
            {
                "name": "z�\"\\\n\t\u{1}", "name_bytes": name, "kind": "file",
                "attr": attrs, "clus": file_clus, "size": 4, "datetime": date,
                "datetime_readable": paladin_core::format_cdate(&date)
            },
            {
                "name": "Empty", "name_bytes": b"Empty", "kind": "directory",
                "attr": 0x0810, "clus": empty, "size": 512, "datetime": [0,0,0,0,0,0,0,0],
                "datetime_readable": null
            }
        ])
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["ls", "--json", "/Folder/Empty"])),
        serde_json::json!([])
    );

    let expected = serde_json::json!([listing[0], listing[1], {
        "name": "gone�", "name_bytes": gone, "kind": "file", "size": 7,
        "attr": 0x0920, "clus": deleted.clus, "datetime": deleted.datetime, "datetime_readable": null
    }]);
    for args in [
        ["ls", "--include-deleted", "--json", "/Folder"],
        ["ls", "--json", "/Folder", "--include-deleted"],
        ["ls", "/Folder", "--include-deleted", "--json"],
    ] {
        assert_eq!(parse_json_output(image.run(&[], &args)), expected);
    }
    let all_root = parse_json_output(image.run(&[], &["ls", "--json", "--include-deleted"]));
    assert_eq!(all_root.as_array().unwrap().len(), 3);
    assert_eq!(all_root[1]["name"], "Old");
    assert_eq!(all_root[1]["kind"], "directory");
    assert_eq!(all_root[1]["attr"], 0x0910);
    assert_eq!(all_root[1]["clus"], dir);
    assert_payload(
        &image.run(&[], &["ls", "--deleted-only"]),
        b"d ----D-X--C-        512 Old\n",
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["ls", "--json", "--deleted-only"])),
        serde_json::json!([all_root[1]])
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["ls", "--deleted-only", "/Folder/Empty", "--json"])),
        serde_json::json!([])
    );

    // Deleting the older file last distinguishes slot order from deletion order.
    image.writable_volume(1536).delete_in(dir, name).unwrap();
    let mut first_deleted = listing[0].clone();
    first_deleted["attr"] = serde_json::json!(attrs | 0x0100);
    let deleted_rows = serde_json::json!([first_deleted, expected[2]]);
    for args in [
        &["ls", "/Folder", "--deleted-only", "--json"][..],
        &[
            "ls",
            "--include-deleted",
            "/Folder",
            "--json",
            "--deleted-only",
        ],
        &[
            "ls",
            "--deleted-only",
            "--json",
            "--include-deleted",
            "/Folder",
        ],
    ] {
        assert_eq!(parse_json_output(image.run(&[], args)), deleted_rows);
    }
    for flag in ["--include-deleted", "--deleted-only"] {
        let failed = image.run(&[], &["ls", flag, "/Old", "--json"]);
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(!failed.stderr.is_empty());
    }
}

#[test]
fn entry_json_exposes_both_timestamps_for_the_selected_record() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let root = volume.boot().root_clus;
    let folder = volume.mkdir(b"Folder").unwrap();
    volume.add_file_in(folder, b"Report", b"draft").unwrap();
    // The /Kernel and /StartOS.HC.Z timestamps from the stock TempleOS ISO.
    let root_date = [0x7f, 0xbc, 0xa3, 0xc8, 0xf9, 0x3e, 0x0b, 0x00];
    let file_date = [0x65, 0x7c, 0xe8, 0xe1, 0x5c, 0x3e, 0x0b, 0x00];
    set_entry_datetime(&mut volume, root, b".", root_date);
    set_entry_datetime(&mut volume, folder, b"Report", file_date);
    volume.delete_in(folder, b"Report").unwrap();
    volume.add_file_in(folder, b"Report", b"published").unwrap();
    drop(volume);

    let inspect = |args: &[&str]| parse_json_output(image.run(&[], args));
    let tree = inspect(&["tree", "--deleted-only", "--json"]);
    let root_stat = inspect(&["stat", "/", "--json"]);
    for entry in [&tree, &root_stat] {
        assert_eq!(entry["datetime"], serde_json::json!(root_date));
        assert_eq!(entry["datetime_readable"], "2017-11-20 18:48:35");
    }

    let listing = inspect(&["ls", "/Folder", "--deleted-only", "--json"]);
    let stat = inspect(&["stat", "/Folder/Report", "--deleted-only", "--json"]);
    let found = inspect(&["find", "Report", "--deleted-only", "--json"]);
    for entry in [
        &listing[0],
        &stat,
        &found[0],
        &tree["children"][0]["children"][0],
    ] {
        assert_eq!(entry["datetime"], serde_json::json!(file_date));
        assert_eq!(entry["datetime_readable"], "2017-06-16 21:10:44");
    }

    let live = inspect(&["stat", "/Folder/Report", "--json"]);
    assert_eq!(
        live["datetime"],
        serde_json::json!([0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        live.get("datetime_readable"),
        Some(&serde_json::Value::Null)
    );
}

#[test]
fn cli_inspects_existing_leading_dot_directories_and_their_contents() {
    let image = TestImage::new(&[(0, 16, b"root file")]);
    let mut volume = image.writable_volume(0);
    let folder = volume.mkdir(b"Xconfig").unwrap();
    volume
        .add_file_in(folder, b"settings", b"original")
        .unwrap();
    // Existing images can contain .config in both the parent's directory
    // record and the folder's self record. Construct those bytes directly.
    for clus in [volume.boot().root_clus, folder] {
        legacy_filename::patch(&mut volume, clus, b"Xconfig", b".config");
    }
    drop(volume);

    let rows = image.json(&[], "ls");
    let stat = parse_json_output(image.run(&[], &["stat", "/.config", "--json"]));
    assert_eq!(rows[1]["name"], ".config");
    assert_eq!(stat["name"], ".config");
    assert_eq!(stat["kind"], "directory");
    assert_eq!(stat["clus"], folder);
    let contents = parse_json_output(image.run(&[], &["ls", "/.config", "--json"]));
    assert_eq!(contents[0]["name"], "settings");
    let hierarchy = image.json(&[], "tree");
    assert_eq!(hierarchy["children"][1]["name"], ".config");
    assert_eq!(hierarchy["children"][1]["children"][0]["name"], "settings");
    let matches =
        parse_json_output(image.run(&[], &["find", "settings", "--under", "/.config", "--json"]));
    assert_eq!(matches[0]["path"], "/.config/settings");
    assert_payload(&image.run(&[], &["cat", "/.config/settings"]), b"original");
}

#[test]
fn ls_json_uses_the_selected_volume_and_leaves_stdout_empty_on_error() {
    let image = TestImage::new(&[(0, 8, b"a"), (0x2000, 12, b"second")]);
    let rows = image.json(&["--offset", "0x2000"], "ls");
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["size"], 6);
    for failed in [
        image.run(&[], &["ls", "--json"]),
        image.run(&["--offset", "0"], &["ls", "/missing", "--json"]),
        image.run(&["--offset", "0"], &["ls", "--json", "/marker"]),
        image.run(
            &["--offset", "0"],
            &["ls", "--include-deleted", "/", "--include-deleted"],
        ),
        image.run(&["--offset", "0"], &["ls", "/", "--include-deleted", "/"]),
        image.run(
            &["--offset", "0"],
            &["ls", "--deleted-only", "/", "--deleted-only"],
        ),
        image.run(&["--offset", "0"], &["ls", "/", "--deleted-only", "/"]),
    ] {
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(!failed.stderr.is_empty());
    }
}

#[test]
fn tree_json_nests_ls_metadata_and_supports_a_subtree() {
    let image = TestImage::new(&[(1536, 32, b"root file")]);
    let mut volume = image.writable_volume(1536);
    let folder = volume.mkdir(b"Old").unwrap();
    volume.add_file_in(folder, b"quoted-\xff", b"data").unwrap();
    legacy_filename::patch(&mut volume, folder, b"quoted-\xff", b"quoted\"\xff");
    volume.mkdir_in(folder, b"Empty").unwrap();
    let gone = b"gone\xfe";
    volume.add_file_in(folder, gone, b"lost").unwrap();
    volume.delete_in(folder, gone).unwrap();
    // The deleted name precedes the live one and references the same directory.
    volume.rename(b"Old", b"Folder").unwrap();
    let root = volume.stat("/").unwrap();
    drop(volume);

    // Build the expected hierarchy from flat ls records, including raw names
    // and timestamps. Only directories acquire a children array.
    let mut top = image.json(&[], "ls");
    let mut nested = parse_json_output(image.run(&[], &["ls", "/Folder", "--json"]));
    nested[1]["children"] = serde_json::json!([]);
    top[1]["children"] = nested;
    let expected = serde_json::json!({
        "name": ".", "name_bytes": b".", "kind": "directory", "attr": root.attr.raw(),
        "clus": root.clus, "size": root.size, "datetime": root.datetime, "datetime_readable": null,
        "children": top
    });
    assert_eq!(image.json(&[], "tree"), expected);
    for command in [["tree", "/Folder", "--json"], ["tree", "--json", "/Folder"]] {
        assert_eq!(parse_json_output(image.run(&[], &command)), top[1]);
    }
    assert_eq!(
        top[1]["children"][0]["name_bytes"],
        serde_json::json!(b"quoted\"\xff")
    );
    assert_eq!(top[1]["children"].as_array().unwrap().len(), 2);
    assert_payload(
        &image.run(&[], &["tree"]),
        "/\n  marker\n  Folder/\n    quoted\"�\n    Empty/\n".as_bytes(),
    );

    let mut all_top = parse_json_output(image.run(&[], &["ls", "--json", "--include-deleted"]));
    let mut all_nested =
        parse_json_output(image.run(&[], &["ls", "/Folder", "--json", "--include-deleted"]));
    assert_eq!(all_top[1]["name"], "Old");
    assert_eq!(all_top[1]["clus"], all_top[2]["clus"]);
    assert_eq!(all_nested[2]["name_bytes"], serde_json::json!(gone));
    all_top[1]["children"] = serde_json::json!([]);
    all_nested[1]["children"] = serde_json::json!([]);
    all_top[2]["children"] = all_nested;
    let mut all_expected = expected;
    all_expected["children"] = all_top;
    assert_eq!(
        parse_json_output(image.run(&[], &["tree", "--include-deleted", "--json"])),
        all_expected
    );
    for args in [
        ["tree", "--json", "/Folder", "--include-deleted"],
        ["tree", "/Folder", "--include-deleted", "--json"],
    ] {
        assert_eq!(
            parse_json_output(image.run(&[], &args)),
            all_expected["children"][2]
        );
    }
    assert_payload(
        &image.run(&[], &["tree", "--include-deleted"]),
        "/\n  marker\n  Old/ [deleted]\n  Folder/\n    quoted\"�\n    Empty/\n    gone� [deleted]\n"
            .as_bytes(),
    );
    let folder = &all_expected["children"][2];
    let mut deleted_subtree = folder.clone();
    deleted_subtree["children"] = serde_json::json!([folder["children"][2]]);
    let mut deleted_tree = all_expected.clone();
    deleted_tree["children"] = serde_json::json!([all_expected["children"][1], deleted_subtree]);
    assert_eq!(
        parse_json_output(image.run(&[], &["tree", "--deleted-only", "--json"])),
        deleted_tree
    );
    for flags in [
        &[
            "tree",
            "--include-deleted",
            "/Folder",
            "--deleted-only",
            "--json",
        ][..],
        &[
            "tree",
            "--deleted-only",
            "--json",
            "--include-deleted",
            "/Folder",
        ],
    ] {
        assert_eq!(parse_json_output(image.run(&[], flags)), deleted_subtree);
    }
    assert_eq!(
        parse_json_output(image.run(&[], &["tree", "/Folder/Empty", "--deleted-only", "--json"])),
        folder["children"][1]
    );
    assert_payload(
        &image.run(&[], &["tree", "--deleted-only"]),
        "/\n  Old/ [deleted]\n  Folder/\n    gone� [deleted]\n".as_bytes(),
    );
    for flag in ["--include-deleted", "--deleted-only"] {
        let failed = image.run(&[], &["tree", flag, "/Old", "--json"]);
        assert!(!failed.status.success() && failed.stdout.is_empty());
    }
}

#[test]
fn tree_and_find_skip_cycles_and_continue_with_later_siblings() {
    let image = TestImage::new(&[(0, 32, b"first")]);
    let mut volume = image.writable_volume(0);
    let folder = volume.mkdir(b"Folder").unwrap();
    volume.mkdir_in(folder, b"Back").unwrap();
    volume.add_file_in(folder, b"tail", b"last").unwrap();
    let nested = volume.mkdir_in(folder, b"Nested").unwrap();
    volume.add_file_in(nested, b"lost", b"data").unwrap();
    volume.delete_in(nested, b"lost").unwrap();
    let root = volume.boot().root_clus;
    let mut sector = volume.read_sectors(folder, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == b"Back")
        .unwrap();
    slot[40..48].copy_from_slice(&root.to_le_bytes());
    volume.write_sectors(folder, &sector).unwrap();
    drop(volume);

    let output = image.run(&[], &["tree", "--json"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cycle detected"));
    let tree: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let children = &tree["children"][1]["children"];
    let back = &children[0];
    assert_eq!(back["name"], "Back");
    assert_eq!(back["clus"], root);
    assert_eq!(back["cycle"], true);
    assert_eq!(back["children"], serde_json::json!([]));
    assert_eq!(children[1]["name"], "tail");

    let filtered = image.run(&[], &["tree", "--deleted-only"]);
    assert!(filtered.status.success());
    assert!(String::from_utf8_lossy(&filtered.stderr).contains("cycle detected"));
    assert_eq!(
        filtered.stdout,
        b"/\n  Folder/\n    Nested/\n      lost [deleted]\n"
    );

    let output = image.run(&[], &["find", "tail", "--json"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cycle detected"));
    let matches: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(matches.as_array().unwrap().len(), 1);
    assert_eq!(matches[0]["path"], "/Folder/tail");

    let scoped = image.run(&[], &["find", "marker", "--under", "/Folder", "--json"]);
    assert!(scoped.status.success());
    assert!(String::from_utf8_lossy(&scoped.stderr).contains("cycle detected"));
    assert_eq!(scoped.stdout, b"[]\n");

    let scoped = image.run(&[], &["tree", "/Folder"]);
    assert!(scoped.status.success());
    assert_eq!(scoped.stdout, b"/Folder\n  Back/\n  tail\n  Nested/\n");
    let scoped = image.run(&[], &["tree", "/Folder", "--json"]);
    assert!(scoped.status.success());
    assert!(String::from_utf8_lossy(&scoped.stderr).contains("cycle detected"));
    let tree: serde_json::Value = serde_json::from_slice(&scoped.stdout).unwrap();
    assert_eq!(tree["children"][0]["name"], "Back");
    assert_eq!(tree["children"][0]["cycle"], true);
    assert_eq!(tree["children"][0]["children"], serde_json::json!([]));
    assert_eq!(tree["children"][1]["name"], "tail");
}

#[test]
fn recursive_commands_keep_json_stdout_empty_on_read_errors() {
    let image = TestImage::new(&[(0, 8, b"a"), (0x2000, 32, b"second")]);
    let mut clean_root = parse_json_output(image.run(&["--offset", "0"], &["stat", "/", "--json"]));
    clean_root["children"] = serde_json::json!([]);
    assert_eq!(
        parse_json_output(image.run(&["--offset", "0"], &["tree", "--deleted-only", "--json"])),
        clean_root
    );
    let flags = ["--offset", "0x2000"];
    assert_eq!(image.json(&flags, "tree")["children"][0]["size"], 6);
    let mut volume = image.writable_volume(0x2000);
    let folder = volume.mkdir(b"Folder").unwrap();
    let nested = volume.mkdir_in(folder, b"Nested").unwrap();
    let good = volume.mkdir(b"Good").unwrap();
    volume.add_file_in(good, b"marker", b"ok").unwrap();
    // The read error occurs after valid ancestors and siblings were traversed.
    volume.write_sectors(nested, &[0; 512]).unwrap();
    drop(volume);
    assert_payload(
        &image.run(&flags, &["find", "marker", "--under", "/Good"]),
        b"/Good/marker\n",
    );
    // Nested's parent record is readable. A depth-2 walk may return that
    // record without reading Nested's damaged directory body.
    assert_payload(
        &image.run(&flags, &["find", "Nested", "--max-depth", "2"]),
        b"/Folder/Nested\n",
    );
    assert_payload(
        &image.run(
            &flags,
            &[
                "find",
                "*",
                "--under",
                "/Folder/Nested",
                "--max-depth",
                "0",
                "--json",
            ],
        ),
        b"[]\n",
    );
    for failed in [
        image.run(&[], &["tree", "--json"]),
        image.run(&flags, &["tree", "--json"]),
        image.run(&flags, &["tree", "--include-deleted", "--json"]),
        image.run(&flags, &["tree", "--deleted-only", "--json"]),
        // "marker" is found before the unreadable nested directory.
        image.run(&flags, &["find", "marker", "--json"]),
        image.run(&flags, &["find", "*", "--deleted-only", "--json"]),
        image.run(&flags, &["tree", "/missing", "--json"]),
        image.run(&flags, &["tree", "--json", "/marker"]),
        image.run(&["--offset", "0"], &["tree", "--json", "--json"]),
        image.run(
            &["--offset", "0"],
            &["tree", "--include-deleted", "/", "--include-deleted"],
        ),
        image.run(&["--offset", "0"], &["tree", "/", "--include-deleted", "/"]),
        image.run(
            &["--offset", "0"],
            &["tree", "--deleted-only", "/", "--deleted-only"],
        ),
        image.run(&["--offset", "0"], &["tree", "/", "/", "--json"]),
    ] {
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(!failed.stderr.is_empty());
    }
}

#[test]
fn stat_reports_one_matching_file_directory_or_root_record() {
    let image = TestImage::new(&[(1536, 32, b"root file")]);
    let mut volume = image.writable_volume(1536);
    let folder = volume.mkdir(b"Folder").unwrap();
    let filename = "report \"é\".txt";
    let placeholder = "report -é-.txt".as_bytes();
    volume.add_file_in(folder, placeholder, b"hello").unwrap();
    legacy_filename::patch(&mut volume, folder, placeholder, filename.as_bytes());
    let root = volume.stat("/").unwrap();
    drop(volume);

    let entries = image.json(&[], "ls");
    let folder_entry = parse_json_output(image.run(&[], &["stat", "--json", "/Folder"]));
    assert_eq!(folder_entry, entries[1]);
    let files = parse_json_output(image.run(&[], &["ls", "/Folder", "--json"]));
    let path = format!("/Folder/{filename}");
    let file_entry = parse_json_output(image.run(&[], &["stat", &path, "--json"]));
    assert_eq!(file_entry, files[0]);
    assert_eq!(file_entry["name"], filename);
    assert_eq!(
        file_entry["name_bytes"],
        serde_json::json!(filename.as_bytes())
    );

    let root_entry = parse_json_output(image.run(&[], &["stat", "/", "--json"]));
    assert_eq!(
        parse_json_output(image.run(&[], &["stat", "--include-deleted", "/", "--json"])),
        root_entry
    );
    assert_eq!(
        root_entry,
        serde_json::json!({
            "name": ".", "name_bytes": b".", "kind": "directory",
            "attr": root.attr.raw(), "clus": root.clus, "size": root.size, "datetime": root.datetime,
            "datetime_readable": null
        })
    );
    let plain = image.run(&[], &["stat", "/Folder"]);
    assert!(plain.status.success());
    assert!(plain.stderr.is_empty());
    let text = std::str::from_utf8(&plain.stdout).unwrap();
    assert!(text.contains("Folder") && text.contains("directory"));
}

#[test]
fn stat_selects_live_or_deleted_metadata_for_reused_names() {
    let image = TestImage::new(&[(1536, 32, b"root")]);
    let mut volume = image.writable_volume(1536);
    let folder = volume.mkdir(b"Old").unwrap();
    volume.add_file_in(folder, b"report", b"draft").unwrap();
    volume.delete_in(folder, b"report").unwrap();
    volume.add_file_in(folder, b"report", b"published").unwrap();
    volume.rename(b"Old", b"Folder").unwrap();
    drop(volume);

    let root = parse_json_output(image.run(&[], &["ls", "--include-deleted", "--json"]));
    let old = parse_json_output(image.run(&[], &["stat", "--json", "/Old", "--include-deleted"]));
    assert_eq!(old, root[1]);
    assert_eq!(old["kind"], "directory");
    assert_ne!(old["attr"].as_u64().unwrap() & 0x0100, 0);
    for args in [
        &["stat", "/Old", "--json"][..],
        &["stat", "--include-deleted", "/Old/report", "--json"],
        &["stat", "--include-deleted", "/Folder/../report", "--json"],
        &["stat", "--deleted-only", "/Old/report", "--json"],
        &["stat", "--deleted-only", "/Folder", "--json"],
        &["stat", "--deleted-only", "/", "--json"],
    ] {
        let failed = image.run(&[], args);
        assert!(!failed.status.success() && failed.stdout.is_empty());
        assert!(!failed.stderr.is_empty());
    }

    let records =
        parse_json_output(image.run(&[], &["ls", "/Folder", "--include-deleted", "--json"]));
    let args = ["stat", "Folder//report/", "--include-deleted", "--json"];
    assert_eq!(parse_json_output(image.run(&[], &args)), records[1]);
    assert_eq!(records[1]["size"], 9);
    let deleted_args = ["stat", "Folder//report/", "--json", "--deleted-only"];
    for command in [
        &deleted_args[..],
        &[
            "stat",
            "--include-deleted",
            "--deleted-only",
            "/Folder/report",
            "--json",
        ],
        &[
            "stat",
            "--deleted-only",
            "/Folder/report",
            "--json",
            "--include-deleted",
        ],
    ] {
        assert_eq!(parse_json_output(image.run(&[], command)), records[0]);
    }

    let mut volume = image.writable_volume(1536);
    // The live file now occupies an earlier slot than the deleted Old directory.
    volume.rename_place(b"marker", b"Old").unwrap();
    volume.delete_in(folder, b"report").unwrap();
    drop(volume);
    assert_eq!(
        parse_json_output(image.run(&[], &["stat", "--deleted-only", "/Old", "--json"])),
        old
    );
    // Both slots now hold deleted records. The first retains the draft's metadata.
    assert_eq!(parse_json_output(image.run(&[], &args)), records[0]);
    assert_eq!(parse_json_output(image.run(&[], &deleted_args)), records[0]);
    assert_eq!(records[0]["size"], 5);
    let plain = image.run(&[], &["stat", "--include-deleted", "/Folder/report"]);
    assert!(plain.status.success() && plain.stderr.is_empty());
    assert_payload(
        &image.run(&[], &["stat", "/Folder/report", "--deleted-only"]),
        &plain.stdout,
    );
    assert!(
        std::str::from_utf8(&plain.stdout)
            .unwrap()
            .contains("0x0920")
    );
}

#[test]
fn stat_selects_the_requested_volume_and_leaves_stdout_empty_on_errors() {
    let image = TestImage::new(&[(0, 8, b"first"), (0x2000, 32, b"second")]);
    let flags = ["--offset", "0x2000"];
    let mut volume = image.writable_volume(0x2000);
    volume.add_file(b"deleted", b"x").unwrap();
    volume.delete(b"deleted").unwrap();
    drop(volume);

    let selected = parse_json_output(image.run(&flags, &["stat", "/marker", "--json"]));
    assert_eq!(selected["size"], 6);
    for failed in [
        image.run(&[], &["stat", "/marker", "--json"]),
        image.run(&flags, &["stat"]),
        image.run(&flags, &["stat", "--json"]),
        image.run(&flags, &["stat", "a", "b", "--json"]),
        image.run(&flags, &["stat", "--json", "/marker", "--json"]),
        image.run(&flags, &["stat", "--include-deleted", "--json"]),
        image.run(&flags, &["stat", "--deleted-only", "--json"]),
        image.run(
            &flags,
            &["stat", "--deleted-only", "/deleted", "--deleted-only"],
        ),
        image.run(&flags, &["stat", "/missing", "--deleted-only", "--json"]),
        image.run(
            &flags,
            &["stat", "/marker", "--include-deleted", "--include-deleted"],
        ),
        image.run(
            &flags,
            &["stat", "/marker", "--include-deleted", "/deleted"],
        ),
        image.run(&flags, &["stat", "/deleted", "--json"]),
        image.run(&flags, &["stat", "/missing", "--json"]),
        image.run(&flags, &["stat", "/marker/child", "--json"]),
    ] {
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(!failed.stderr.is_empty());
    }
}

#[test]
fn find_path_bytes_address_exact_members_in_each_image_command() {
    let image = TestImage::new(&[(512, 64, b"root")]);
    let mut volume = image.writable_volume(512);
    let folder = volume.mkdir(b"D\xff").unwrap();
    volume.add_file_in(folder, b"x\xfe", b"other").unwrap();
    volume.add_file_in(folder, b"x\xff", b"deleted").unwrap();
    volume.delete_in(folder, b"x\xff").unwrap();
    volume.add_file_in(folder, b"x\xff", b"target").unwrap();
    assert_eq!(volume.stat_bytes(b"//D\xff//x\xff/").unwrap().size, 6);
    drop(volume);

    let raw = &["--path-bytes"];
    let folders = parse_json_output(image.run(&[], &["find", "D?", "--json"]));
    let scope = folders[0]["path_bytes"].to_string();
    let matches = parse_json_output(image.run(raw, &["find", "x?", "--under", &scope, "--json"]));
    assert_eq!(matches[0]["path"], matches[1]["path"]);
    let row = matches
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name_bytes"] == serde_json::json!(b"x\xff"))
        .unwrap();
    let path = row["path_bytes"].to_string();
    let stat = parse_json_output(image.run(raw, &["stat", &path, "--json"]));
    assert_eq!(stat["name_bytes"], row["name_bytes"]);
    assert_eq!(stat["size"], 6);
    let deleted = parse_json_output(image.run(raw, &["stat", &path, "--deleted-only", "--json"]));
    assert_eq!(deleted["size"], 7);

    let ls = parse_json_output(image.run(raw, &["ls", &scope, "--json"]));
    let tree = parse_json_output(image.run(raw, &["tree", &scope, "--json"]));
    assert_eq!(tree["children"], ls);
    assert_eq!(ls.as_array().unwrap().len(), 2);
    let report = parse_json_output(image.run(raw, &["cat", &path, "--json"]));
    assert_eq!(report["source_path_bytes"], row["path_bytes"]);
    assert_eq!(report["contents_base64"], "dGFyZ2V0");
    let output_dir = tempfile::tempdir().unwrap();
    let output = output_dir.path().join("[47,255]");
    let report =
        parse_json_output(image.run(raw, &["extract", &path, output.to_str().unwrap(), "--json"]));
    assert_eq!(report["source_path_bytes"], row["path_bytes"]);
    assert_eq!(fs::read(output).unwrap(), b"target");

    let compressed = parse_json_output(image.run(raw, &["compress", &path, "--json"]));
    assert_eq!(compressed["original_path_bytes"], row["path_bytes"]);
    let archive = compressed["resulting_path_bytes"].to_string();
    assert_payload(
        &image.run(raw, &["cat", &archive, "--decompress"]),
        b"target",
    );
    let expanded = parse_json_output(image.run(raw, &["decompress", &archive, "--json"]));
    assert_eq!(expanded["resulting_path_bytes"], row["path_bytes"]);
    assert_payload(&image.run(raw, &["cat", &path]), b"target");
    assert_payload(
        &image.run(
            raw,
            &["cat", &serde_json::json!(b"/D\xff/x\xfe").to_string()],
        ),
        b"other",
    );
}

#[test]
fn byte_path_syntax_is_explicit_and_rejects_invalid_members_before_writing() {
    let image = TestImage::new(&[(0, 16, b"normal")]);
    image
        .writable_volume(0)
        .add_file(b"[47,255]", b"literal")
        .unwrap();
    assert_payload(&image.run(&[], &["cat", "[47,255]"]), b"literal");
    let before = fs::read(&image.0).unwrap();
    for path in [
        "marker",
        "null",
        "[256]",
        "[-1]",
        "[1.5]",
        "[true]",
        "[\"120\"]",
        "[47,46,46,47,120]",
    ] {
        let result = image.run(&["--path-bytes"], &["compress", path, "--json"]);
        assert!(!result.status.success(), "{path}");
        assert!(result.stdout.is_empty());
    }
    assert_eq!(fs::read(&image.0).unwrap(), before);
}

#[test]
fn find_returns_absolute_paths_and_metadata_for_files_and_directories() {
    let image = TestImage::new(&[(1536, 32, b"root file")]);
    let mut volume = image.writable_volume(1536);
    let raw_parent = volume.mkdir(b"G\xff").unwrap();
    volume.add_file_in(raw_parent, b"node", b"first").unwrap();
    let directory = volume.mkdir(b"node").unwrap();
    volume.add_file_in(directory, b"node", b"second").unwrap();
    volume.add_file_in(directory, b"gone", b"").unwrap();
    volume.delete_in(directory, b"gone").unwrap();
    drop(volume);

    // The raw parent name cannot be supplied as a UTF-8 stat path. Its child
    // still has to be found, and its absolute path must survive the JSON trip.
    let tree = image.json(&[], "tree");
    let root = image.json(&[], "ls");
    let nested = parse_json_output(image.run(&[], &["ls", "/node", "--json"]));
    let expected = [
        (&tree["children"][1]["children"][0], &b"/G\xff/node"[..]),
        (&root[2], &b"/node"[..]),
        (&nested[0], &b"/node/node"[..]),
    ]
    .map(|(metadata, path)| {
        let mut row = metadata.clone();
        row["path"] = serde_json::json!(String::from_utf8_lossy(path));
        row["path_bytes"] = serde_json::json!(path);
        row
    });
    for command in [["find", "node", "--json"], ["find", "--json", "node"]] {
        assert_eq!(
            parse_json_output(image.run(&[], &command)),
            serde_json::json!(expected)
        );
    }
    // Search through both directories, even when only files can be returned.
    let files = image.run(
        &[],
        &["find", "--type", "file", "--ignore-case", "N?DE", "--json"],
    );
    assert_eq!(
        parse_json_output(files),
        serde_json::json!([expected[0], expected[2]])
    );
    assert_payload(
        &image.run(&[], &["find", "node", "--type", "dir"]),
        b"/node\n",
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["find", "--json", "marker", "--type", "dir"])),
        serde_json::json!([])
    );
    // * lists live entries in depth-first disk order and skips structural links.
    assert_payload(
        &image.run(&[], &["find", "*"]),
        "/marker\n/G�\n/G�/node\n/node\n/node/node\n".as_bytes(),
    );
}

#[test]
fn find_globs_match_the_whole_basename_as_bytes() {
    let image = TestImage::new(&[(0, 32, b"first")]);
    let mut volume = image.writable_volume(0);
    let dir = volume.mkdir(b"Nested").unwrap();
    volume.add_file_in(dir, b"x\xfd", b"one raw byte").unwrap();
    volume
        .add_file_in(dir, "xé".as_bytes(), b"two UTF-8 bytes")
        .unwrap();
    volume
        .add_file_in(dir, b"x[1]", b"literal brackets")
        .unwrap();
    drop(volume);

    let found = parse_json_output(image.run(&[], &["find", "x?", "--json"]));
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["name_bytes"], serde_json::json!(b"x\xfd"));
    assert_eq!(found[0]["path_bytes"], serde_json::json!(b"/Nested/x\xfd"));
    for (pattern, expected) in [
        ("x??", "/Nested/xé\n"),
        ("x[1]", "/Nested/x[1]\n"),
        ("**mark*er*", "/marker\n"),
    ] {
        assert_payload(&image.run(&[], &["find", pattern]), expected.as_bytes());
    }
    for pattern in ["Marker", "mark", "*Nested*x*"] {
        assert_eq!(
            parse_json_output(image.run(&[], &["find", pattern, "--json"])),
            serde_json::json!([])
        );
    }
}

#[test]
fn find_can_include_tombstones_without_following_deleted_directories() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let folder = volume.mkdir(b"Old").unwrap();
    volume.add_file_in(folder, b"Live", b"current").unwrap();
    let name = b"Lo\xfft";
    volume.add_file_in(folder, name, b"lost").unwrap();
    volume.delete_in(folder, name).unwrap();
    // Both parent records reference the same cluster. Only Current owns its children.
    volume.rename(b"Old", b"Current").unwrap();
    let deleted_file = volume
        .read_dir(folder)
        .unwrap()
        .into_iter()
        .find(|e| e.name == name)
        .unwrap();
    drop(volume);

    for flags in [
        &[][..],
        &["--include-deleted", "--lacks-attr", "deleted"][..],
    ] {
        let mut command = vec!["find", "*"];
        command.extend_from_slice(flags);
        assert_payload(
            &image.run(&[], &command),
            b"/marker\n/Current\n/Current/Live\n",
        );
    }
    assert_payload(
        &image.run(&[], &["find", "--include-deleted", "*"]),
        "/marker\n/Old\n/Current\n/Current/Live\n/Current/Lo�t\n".as_bytes(),
    );
    assert_payload(
        &image.run(
            &[],
            &["find", "*", "--has-attr", "deleted", "--include-deleted"],
        ),
        "/Old\n/Current/Lo�t\n".as_bytes(),
    );
    let rows = parse_json_output(image.run(
        &[],
        &[
            "find",
            "lo?t",
            "--under",
            "/Current",
            "--type",
            "file",
            "--ignore-case",
            "--min-size",
            "4",
            "--max-depth",
            "1",
            "--has-attr",
            "deleted",
            "--include-deleted",
            "--json",
        ],
    ));
    assert_eq!(
        rows,
        serde_json::json!([{
            "path": "/Current/Lo�t", "path_bytes": b"/Current/Lo\xfft",
            "name": "Lo�t", "name_bytes": name, "kind": "file", "size": 4,
            "attr": deleted_file.attr.raw(), "clus": deleted_file.clus, "datetime": deleted_file.datetime,
            "datetime_readable": null
        }])
    );
    // Recreate the file at the same path. Its original slot still holds the deleted record.
    image
        .writable_volume(0)
        .add_file_in(folder, name, b"replacement")
        .unwrap();
    for args in [
        &["find", "--deleted-only", "*"][..],
        &["find", "--include-deleted", "*", "--deleted-only"],
        &["find", "--deleted-only", "*", "--include-deleted"],
    ] {
        assert_payload(&image.run(&[], args), "/Old\n/Current/Lo�t\n".as_bytes());
    }
    assert_payload(
        &image.run(&[], &["find", "*", "--type", "dir", "--deleted-only"]),
        b"/Old\n",
    );
    let filtered = parse_json_output(image.run(
        &[],
        &[
            "find",
            "--deleted-only",
            "lo?t",
            "--under",
            "/Current",
            "--ignore-case",
            "--type",
            "file",
            "--min-depth",
            "1",
            "--max-depth",
            "1",
            "--min-size",
            "4",
            "--max-size",
            "4",
            "--has-attr",
            "archive",
            "--lacks-attr",
            "hidden",
            "--json",
        ],
    ));
    assert_eq!(filtered, rows);
    assert_eq!(
        parse_json_output(image.run(
            &[],
            &[
                "find",
                "*",
                "--lacks-attr",
                "deleted",
                "--deleted-only",
                "--json"
            ]
        )),
        serde_json::json!([])
    );
    for flag in ["--include-deleted", "--deleted-only"] {
        let under_deleted = image.run(&[], &["find", "*", flag, "--under", "/Old", "--json"]);
        assert!(!under_deleted.status.success());
        assert!(under_deleted.stdout.is_empty());
    }
}

#[test]
fn find_attributes_match_all_required_bits_and_no_excluded_bits() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let folder = volume.mkdir(b"Folder").unwrap();
    volume.add_file_in(folder, b"Packed", b"data").unwrap();
    volume.add_file_in(folder, b"gone", b"old").unwrap();
    volume.delete_in(folder, b"gone").unwrap();
    let mut sector = volume.read_sectors(folder, 1).unwrap();
    let (slots, _) = sector.as_chunks_mut::<DIR_ENTRY_SIZE>();
    let slot = slots
        .iter_mut()
        .find(|slot| DirEntry::parse(slot.as_slice()).unwrap().name == b"Packed")
        .unwrap();
    // Read-only, archive, compressed, contiguous, and an unnamed high bit.
    slot[..2].copy_from_slice(&0x8c21_u16.to_le_bytes());
    volume.write_sectors(folder, &sector).unwrap();
    drop(volume);

    for (filters, expected) in [
        (
            &["--has-attr", "read-only,COMPRESSED"][..],
            "/Folder/Packed\n",
        ),
        (&["--has-attr", "archive", "--has-attr", "dir"], ""),
        (
            &["--lacks-attr", "dir", "--lacks-attr", "READ_ONLY"],
            "/marker\n",
        ),
        (&["--lacks-attr", "archive,read-only"], "/Folder\n"),
        (
            &["--has-attr", "dir", "--lacks-attr", "VOL_ID"],
            "/Folder\n",
        ),
        (&["--has-attr", "archive", "--lacks-attr", "archive"], ""),
        (&["--has-attr", "deleted"], ""),
    ] {
        let mut command = vec!["find", "*"];
        command.extend_from_slice(filters);
        assert_payload(&image.run(&[], &command), expected.as_bytes());
    }
    let numeric = [
        "find",
        "--has-attr",
        "32768",
        "*",
        "--lacks-attr",
        "0x10",
        "--json",
    ];
    let found = parse_json_output(image.run(&[], &numeric));
    assert_eq!(
        found,
        parse_json_output(image.run(&[], &["find", "Packed", "--json"]))
    );
    assert_eq!(found[0]["attr"], 0x8c21);
}

#[test]
fn find_size_bounds_select_files_by_inclusive_byte_size() {
    let image = TestImage::new(&[(0, 32, b"123456")]);
    let mut volume = image.writable_volume(0);
    let folder = volume.mkdir(b"Folder").unwrap();
    volume.add_file_in(folder, b"empty", b"").unwrap();
    volume.add_file_in(folder, b"three", b"123").unwrap();
    volume.add_file(b"seven", b"1234567").unwrap();
    drop(volume);

    for (args, expected) in [
        (&["--max-size", "0"][..], "/Folder/empty\n"),
        (&["--min-size", "6"][..], "/marker\n/seven\n"),
        (
            &["--min-size", "3", "--max-size", "6"][..],
            "/marker\n/Folder/three\n",
        ),
        (&["--type", "dir", "--min-size", "0"][..], ""),
    ] {
        let mut command = vec!["find", "*"];
        command.extend_from_slice(args);
        assert_payload(&image.run(&[], &command), expected.as_bytes());
    }
}

#[test]
fn find_modified_bounds_compare_recorded_seconds_and_traverse_unmatched_parents() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let root = volume.boot().root_clus;
    let folder = volume.mkdir(b"Folder").unwrap();
    volume.add_file_in(folder, b"Report", b"draft").unwrap();
    // Day 730543 is 2000-02-29. The file's fraction is just after noon
    // but still displays as 12:00:00. Its parent is dated midnight the next day.
    let file_date = ((730_543_u64 << 32) + (1 << 31) + (1 << 14)).to_le_bytes();
    set_entry_datetime(&mut volume, folder, b"Report", file_date);
    set_entry_datetime(
        &mut volume,
        root,
        b"Folder",
        (730_544_u64 << 32).to_le_bytes(),
    );
    volume.delete_in(folder, b"Report").unwrap();
    volume.add_file_in(folder, b"Report", b"new").unwrap();
    drop(volume);

    for (bounds, paths) in [
        (&["--modified-before", "2000-03-01"][..], "/Folder/Report\n"),
        (&["--modified-before", "2000-02-29T12:00:00"], ""),
        (&["--modified-after", "2000-02-29 12:00:00"], "/Folder\n"),
        (&["--modified-on", "2000-02-29"], "/Folder/Report\n"),
        (&["--modified-on", "2000-03-01"], "/Folder\n"),
        (
            &["--modified-between", "2000-02-28", "2000-02-29"],
            "/Folder/Report\n",
        ),
        (
            &["--modified-between", "2000-02-29", "2000-03-01"],
            "/Folder\n/Folder/Report\n",
        ),
        (
            &[
                "--modified-between",
                "2000-03-01",
                "2000-03-02",
                "--modified-on",
                "2000-02-29",
            ],
            "",
        ),
        (
            &[
                "--modified-after",
                "2000-03-01",
                "--modified-between",
                "2000-02-28",
                "2000-02-29",
            ],
            "",
        ),
        (
            &[
                "--modified-on",
                "2000-02-29",
                "--modified-before",
                "2000-02-29",
            ],
            "",
        ),
        (
            &[
                "--modified-after",
                "2000-03-01",
                "--modified-on",
                "2000-02-29",
            ],
            "",
        ),
        (
            &["--modified-after", "-0001-12-31"],
            "/Folder\n/Folder/Report\n",
        ),
        (
            &[
                "--modified-after",
                "2000-02-29",
                "--modified-before",
                "2000-02-29",
            ],
            "",
        ),
    ] {
        let mut command = vec!["find", "*", "--include-deleted"];
        command.extend_from_slice(bounds);
        assert_payload(&image.run(&[], &command), paths.as_bytes());
    }

    let found = parse_json_output(image.run(
        &[],
        &[
            "find",
            "--modified-before",
            "2000-03-01",
            "--modified-between",
            "2000-02-28",
            "2000-03-01",
            "--modified-on",
            "2000-02-29",
            "--modified-set",
            "--under",
            "/Folder",
            "rep*",
            "--modified-after",
            "2000-02-29",
            "--ignore-case",
            "--type",
            "file",
            "--has-attr",
            "archive",
            "--min-size",
            "5",
            "--max-depth",
            "1",
            "--deleted-only",
            "--json",
        ],
    ));
    assert_eq!(found.as_array().unwrap().len(), 1);
    assert_eq!(found[0]["path"], "/Folder/Report");
    assert_eq!(found[0]["datetime"], serde_json::json!(file_date));
    assert_eq!(found[0]["datetime_readable"], "2000-02-29 12:00:00");
}

#[test]
fn find_calendar_day_filters_include_every_tick_of_the_requested_days() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let leap_day = 730_543_i32; // 2000-02-29
    for (name, day, ticks) in [
        ("Previous", leap_day - 1, u32::MAX),
        ("Midnight", leap_day, 0),
        ("LastTick", leap_day, u32::MAX),
        ("Next", leap_day + 1, 0),
        ("EpochTick", 0, 1),
        ("Latest", i32::MAX, u32::MAX),
    ] {
        volume.add_file(name.as_bytes(), b"x").unwrap();
        let root = volume.boot().root_clus;
        let date = ((i64::from(day) << 32) | i64::from(ticks)).to_le_bytes();
        set_entry_datetime(&mut volume, root, name.as_bytes(), date);
    }
    drop(volume);

    for (date, paths) in [
        ("2000-02-29", "/Midnight\n/LastTick\n"),
        // The all-zero marker also displays on epoch day if decoded literally.
        ("0000-01-01", "/EpochTick\n"),
        ("5879614-07-20", "/Latest\n"),
        ("-5879615-06-14", ""),
    ] {
        assert_payload(
            &image.run(&[], &["find", "--modified-on", date, "*"]),
            paths.as_bytes(),
        );
        assert_payload(
            &image.run(&[], &["find", "--modified-between", date, date, "*"]),
            paths.as_bytes(),
        );
    }
    for (start, end, paths) in [
        (
            "2000-02-28",
            "2000-02-29",
            "/Previous\n/Midnight\n/LastTick\n",
        ),
        ("2000-02-29", "2000-03-01", "/Midnight\n/LastTick\n/Next\n"),
        (
            "2000-02-28",
            "2000-03-01",
            "/Previous\n/Midnight\n/LastTick\n/Next\n",
        ),
    ] {
        assert_payload(
            &image.run(&[], &["find", "*", "--modified-between", start, end]),
            paths.as_bytes(),
        );
    }
}

#[test]
fn find_modified_set_and_unset_partition_files_and_directories_by_raw_timestamp() {
    let image = TestImage::new(&[(0, 32, b"root")]);
    let mut volume = image.writable_volume(0);
    let root = volume.boot().root_clus;
    let folder = volume.mkdir(b"Dated").unwrap();
    set_entry_datetime(&mut volume, root, b"Dated", (1_u64 << 32).to_le_bytes());
    let undated = volume.mkdir_in(folder, b"Undated").unwrap();
    volume.add_file_in(undated, b"EpochTick", b"x").unwrap();
    set_entry_datetime(&mut volume, undated, b"EpochTick", 1_u64.to_le_bytes());
    volume.add_file_in(folder, b"Report", b"old").unwrap();
    volume.delete_in(folder, b"Report").unwrap();
    drop(volume);

    assert_payload(
        &image.run(&[], &["find", "--modified-set", "*"]),
        b"/Dated\n/Dated/Undated/EpochTick\n",
    );
    assert_payload(
        &image.run(&[], &["find", "*", "--type", "dir", "--modified-set"]),
        b"/Dated\n",
    );
    for flags in [
        ["--modified-set", "--modified-unset"],
        ["--modified-unset", "--modified-set"],
    ] {
        assert_eq!(
            parse_json_output(image.run(&[], &["find", "*", flags[0], flags[1], "--json"])),
            serde_json::json!([])
        );
    }
    assert_payload(
        &image.run(&[], &["find", "--modified-unset", "*"]),
        b"/marker\n/Dated/Undated\n",
    );
    assert_payload(
        &image.run(&[], &["find", "*", "--type", "dir", "--modified-unset"]),
        b"/Dated/Undated\n",
    );
    let deleted = parse_json_output(image.run(
        &[],
        &[
            "find",
            "rep*",
            "--under",
            "/Dated",
            "--ignore-case",
            "--type",
            "file",
            "--modified-unset",
            "--deleted-only",
            "--has-attr",
            "archive",
            "--min-size",
            "3",
            "--max-depth",
            "1",
            "--json",
        ],
    ));
    assert_eq!(deleted.as_array().unwrap().len(), 1);
    assert_eq!(deleted[0]["path"], "/Dated/Report");
    assert_eq!(
        deleted[0]["datetime"],
        serde_json::json!([0, 0, 0, 0, 0, 0, 0, 0])
    );
    assert_eq!(
        deleted[0].get("datetime_readable"),
        Some(&serde_json::Value::Null)
    );

    for dated_filter in [
        &["--modified-on", "0000-01-01"][..],
        &["--modified-between", "0000-01-01", "0000-01-02"],
        &["--modified-after", "-0001-12-31"],
        &["--modified-before", "0000-01-03"],
    ] {
        let mut args = vec!["find", "*"];
        args.extend_from_slice(dated_filter);
        args.extend_from_slice(&["--modified-unset", "--json"]);
        assert_eq!(
            parse_json_output(image.run(&[], &args)),
            serde_json::json!([])
        );
    }
}

#[test]
fn find_under_limits_traversal_and_preserves_absolute_paths() {
    let image = TestImage::new(&[(1536, 48, b"root")]);
    let mut volume = image.writable_volume(1536);
    let library = volume.mkdir(b"Library").unwrap();
    let code = volume.mkdir_in(library, b"Code").unwrap();
    let nested = volume.mkdir_in(code, b"ReadMe\xff").unwrap();
    volume.add_file_in(nested, b"ReadMe", b"inside").unwrap();
    let sibling = volume.mkdir_in(library, b"CodeSamples").unwrap();
    volume.add_file_in(sibling, b"ReadMe", b"outside").unwrap();
    drop(volume);

    let files = parse_json_output(image.run(
        &[],
        &[
            "find",
            "--under",
            "Library//Code/",
            "--type",
            "file",
            "readme*",
            "--has-attr",
            "archive,contiguous",
            "--lacks-attr",
            "hidden",
            "--min-size",
            "6",
            "--max-depth",
            "2",
            "--min-depth",
            "2",
            "--ignore-case",
            "--max-size",
            "6",
            "--json",
        ],
    ));
    assert_eq!(files.as_array().unwrap().len(), 1);
    assert_eq!(files[0]["path"], "/Library/Code/ReadMe�/ReadMe");
    assert_eq!(
        files[0]["path_bytes"],
        serde_json::json!(b"/Library/Code/ReadMe\xff/ReadMe")
    );
    assert_eq!(files[0]["kind"], "file");
    assert_eq!(files[0]["size"], 6);
    for (depth, expected) in [
        ("0", ""),
        ("1", "/Library/Code/ReadMe�\n"),
        ("2", "/Library/Code/ReadMe�\n/Library/Code/ReadMe�/ReadMe\n"),
    ] {
        assert_payload(
            &image.run(
                &[],
                &[
                    "find",
                    "--max-depth",
                    depth,
                    "*",
                    "--under",
                    "/Library/Code",
                ],
            ),
            expected.as_bytes(),
        );
    }
    assert_payload(
        &image.run(
            &[],
            &[
                "find",
                "ReadMe*",
                "--type",
                "dir",
                "--under",
                "/Library/Code",
            ],
        ),
        "/Library/Code/ReadMe�\n".as_bytes(),
    );
    assert_payload(
        &image.run(&[], &["find", "Code", "--under", "/Library/Code"]),
        b"",
    );
    // The minimum skips Code and CodeSamples while continuing into both.
    assert_payload(
        &image.run(
            &[],
            &["find", "*", "--under", "/Library", "--min-depth", "2"],
        ),
        "/Library/Code/ReadMe�\n/Library/Code/ReadMe�/ReadMe\n/Library/CodeSamples/ReadMe\n"
            .as_bytes(),
    );
    assert_payload(
        &image.run(
            &[],
            &[
                "find",
                "--min-depth",
                "2",
                "--under",
                "/Library",
                "*",
                "--max-depth",
                "2",
            ],
        ),
        "/Library/Code/ReadMe�\n/Library/CodeSamples/ReadMe\n".as_bytes(),
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["find", "*", "--json", "--under", "/"])),
        parse_json_output(image.run(&[], &["find", "*", "--json"])),
    );
    assert_eq!(
        parse_json_output(image.run(&[], &["find", "*", "--min-depth", "0", "--json"])),
        parse_json_output(image.run(&[], &["find", "*", "--json"])),
    );
}

#[test]
fn find_ignore_case_matches_files_and_directories_and_preserves_metadata() {
    let image = TestImage::new(&[(0, 32, b"x")]);
    let mut volume = image.writable_volume(0);
    let dir = volume.mkdir(b"NoDe").unwrap();
    volume.add_file_in(dir, b"nODE", b"data").unwrap();
    drop(volume);

    let exact_dir = parse_json_output(image.run(&[], &["find", "NoDe", "--json"]));
    let exact_file = parse_json_output(image.run(&[], &["find", "nODE", "--json"]));
    let expected = serde_json::json!([exact_dir[0], exact_file[0]]);
    for args in [
        ["--ignore-case", "--json", "no*e"],
        ["--json", "--ignore-case", "no*e"],
        ["no*e", "--ignore-case", "--json"],
        ["no*e", "--json", "--ignore-case"],
        ["--ignore-case", "no*e", "--json"],
        ["--json", "no*e", "--ignore-case"],
    ] {
        assert_eq!(
            parse_json_output(image.run(&[], &["find", args[0], args[1], args[2]])),
            expected,
            "find {args:?}"
        );
    }
    assert_payload(&image.run(&[], &["find", "node"]), b"");
    assert_payload(
        &image.run(&[], &["find", "node", "--ignore-case"]),
        b"/NoDe\n/NoDe/nODE\n",
    );
}

#[test]
fn find_ignore_case_folds_ascii_on_raw_bytes() {
    let image = TestImage::new(&[(0, 32, b"x")]);
    let mut volume = image.writable_volume(0);
    volume.add_file(b"Fi\xff.HC", b"one byte").unwrap();
    volume.add_file("FiÉ.HC".as_bytes(), b"two bytes").unwrap();
    drop(volume);

    let raw = parse_json_output(image.run(&[], &["find", "--ignore-case", "fi?.hc", "--json"]));
    assert_eq!(raw.as_array().unwrap().len(), 1);
    assert_eq!(raw[0]["path_bytes"], serde_json::json!(b"/Fi\xff.HC"));
    assert_payload(
        &image.run(&[], &["find", "fi??.hc", "--ignore-case"]),
        "/FiÉ.HC\n".as_bytes(),
    );
    assert_payload(&image.run(&[], &["find", "fié.hc", "--ignore-case"]), b"");
}

#[test]
fn find_uses_the_selected_volume_and_rejects_invalid_invocations() {
    let image = TestImage::new(&[(0, 8, b"a"), (0x2000, 12, b"second")]);
    let flags = ["--offset", "0x2000"];
    let rows = parse_json_output(image.run(&flags, &["find", "marker", "--json"]));
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["size"], 6);
    assert_eq!(
        parse_json_output(image.run(&flags, &["find", "MARKER", "--json", "--ignore-case"])),
        rows,
    );
    for flag in ["--has-attr", "--lacks-attr"] {
        for value in ["", "--json", "hidden,", "unknown", "-1", "65536", "0x10000"] {
            let output = image.run(&flags, &["find", "*", flag, value]);
            assert!(!output.status.success(), "{flag} {value}");
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
    }
    for flag in ["--min-size", "--max-size"] {
        for command in [
            vec!["find", "*", flag],
            vec!["find", flag, "--json", "*"],
            vec!["find", "*", flag, "-1"],
            vec!["find", "*", flag, "1.5"],
            vec!["find", "*", flag, "18446744073709551616"],
            vec!["find", flag, "0", "*", flag, "1"],
        ] {
            let output = image.run(&flags, &command);
            assert!(!output.status.success(), "{command:?}");
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
    }
    for flag in ["--modified-after", "--modified-before", "--modified-on"] {
        for command in [
            vec!["find", "*", flag],
            vec!["find", "*", flag, "--json"],
            vec!["find", flag, "2017-11-20", "*", flag, "2017-11-20"],
            vec!["find", "*", flag, "1900-02-29", "--json"],
            vec!["find", "*", flag, "2017-11-20T24:00:00", "--json"],
            vec!["find", "*", flag, "2017-11-20T00:00:00Z", "--json"],
        ] {
            let output = image.run(&flags, &command);
            assert!(!output.status.success(), "{command:?}");
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
    }
    let between = "--modified-between";
    for dates in [
        &[][..],
        &["2017-11-20"],
        &["2017-11-20", "--type", "file"],
        &["2017-11-21", "2017-11-20"],
        &["2017-02-29", "2017-11-20"],
        &["2017-11-20", "2017-11-31"],
        &["2017-11-20T00:00:00", "2017-11-21"],
        &["2017-11-20", "2017-11-21 00:00:00"],
        &[
            "2017-11-20",
            "2017-11-21",
            between,
            "2017-11-20",
            "2017-11-21",
        ],
    ] {
        let mut command = vec!["find", "*", "--json", between];
        command.extend_from_slice(dates);
        let output = image.run(&flags, &command);
        assert!(!output.status.success(), "{command:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    for output in [
        image.run(
            &flags,
            &[
                "find",
                "*",
                "--modified-on",
                "2017-11-20T00:00:00",
                "--json",
            ],
        ),
        image.run(
            &flags,
            &[
                "find",
                "*",
                "--modified-on",
                "2017-11-20 00:00:00",
                "--json",
            ],
        ),
        image.run(
            &flags,
            &[
                "find",
                "*",
                "--modified-before",
                "2017-11-20",
                "--modified-after",
                "2017-11-21",
                "--json",
            ],
        ),
        image.run(&[], &["find", "marker", "--json"]),
        image.run(&flags, &["find", "*", "--has-attr"]),
        image.run(&flags, &["find", "*", "--lacks-attr"]),
        image.run(&flags, &["find", "--include-deleted"]),
        image.run(&flags, &["find", "--deleted-only", "--json"]),
        image.run(&flags, &["find", "--modified-unset", "--json"]),
        image.run(&flags, &["find", "--modified-set", "--json"]),
        image.run(&flags, &["find", "--modified-set", "*", "--modified-set"]),
        image.run(
            &flags,
            &["find", "--modified-unset", "*", "--modified-unset"],
        ),
        image.run(&flags, &["find", "--deleted-only", "*", "--deleted-only"]),
        image.run(
            &flags,
            &["find", "--include-deleted", "*", "--include-deleted"],
        ),
        image.run(&flags, &["find", "--json"]),
        image.run(&flags, &["find", "", "--json"]),
        image.run(
            &flags,
            &["find", "*", "--max-size", "1", "--min-size", "2", "--json"],
        ),
        image.run(&flags, &["find", "/marker", "--json"]),
        image.run(&flags, &["find", "a", "b", "--json"]),
        image.run(&flags, &["find", "--json", "*", "--json"]),
        image.run(&flags, &["find", "--ignore-case", "--json"]),
        image.run(&flags, &["find", "--ignore-case", "*", "--ignore-case"]),
        image.run(&flags, &["find", "--ignore-case", "*", "extra"]),
        image.run(&flags, &["find", "*", "--type"]),
        image.run(&flags, &["find", "--type", "file"]),
        image.run(&flags, &["find", "*", "--type", "unknown"]),
        image.run(&flags, &["find", "--type", "--json", "*"]),
        image.run(&flags, &["find", "--type", "file", "*", "--type", "dir"]),
        image.run(&flags, &["find", "*", "--under"]),
        image.run(&flags, &["find", "--under", "/"]),
        image.run(&flags, &["find", "--under", "/", "*", "--under", "/"]),
        image.run(&flags, &["find", "*", "--json", "--under", "/missing"]),
        image.run(&flags, &["find", "*", "--json", "--under", "/marker"]),
        image.run(&flags, &["find", "*", "--max-depth"]),
        image.run(&flags, &["find", "*", "--max-depth", "--json"]),
        image.run(&flags, &["find", "*", "--max-depth", "-1"]),
        image.run(&flags, &["find", "*", "--max-depth", "1.5"]),
        image.run(
            &flags,
            &["find", "*", "--max-depth", "18446744073709551616"],
        ),
        image.run(
            &flags,
            &["find", "--max-depth", "2", "*", "--max-depth", "1"],
        ),
        image.run(
            &flags,
            &["find", "*", "--max-depth", "0", "--under", "/missing"],
        ),
        image.run(&flags, &["find", "*", "--min-depth"]),
        image.run(&flags, &["find", "*", "--min-depth", "--json"]),
        image.run(&flags, &["find", "*", "--min-depth", "-1"]),
        image.run(&flags, &["find", "*", "--min-depth", "1.5"]),
        image.run(
            &flags,
            &["find", "*", "--min-depth", "18446744073709551616"],
        ),
        image.run(
            &flags,
            &["find", "--min-depth", "0", "*", "--min-depth", "1"],
        ),
        image.run(
            &flags,
            &[
                "find",
                "--max-depth",
                "1",
                "*",
                "--min-depth",
                "2",
                "--json",
            ],
        ),
    ] {
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn root_ls_and_tree_reject_a_redirected_self_record_but_stat_preserves_it() {
    let image = TestImage::new(&[(0, 32, b"root data")]);
    let (root, child) = {
        let mut volume = image.writable_volume(0);
        let child = volume.mkdir(b"sub").unwrap();
        volume.add_file_in(child, b"nested", b"child data").unwrap();
        let root = volume.boot().root_clus;
        let mut sector = volume.read_sectors(root, 1).unwrap();
        sector[40..48].copy_from_slice(&child.to_le_bytes());
        volume.write_sectors(root, &sector).unwrap();
        (root, child)
    };

    // An explicit offset permits forensic inspection despite the inconsistent root record.
    let flags = ["--offset", "0"];
    for command in ["ls", "tree"] {
        for args in [
            vec![command],
            vec![command, "/"],
            vec![command, "///", "--json"],
        ] {
            let output = image.run(&flags, &args);
            assert!(!output.status.success(), "{args:?}");
            assert!(output.stdout.is_empty(), "{args:?}");
            let diagnostic = String::from_utf8(output.stderr).unwrap();
            assert!(
                diagnostic.contains(&format!(
                    "root directory self-record points to cluster {child}"
                )),
                "{diagnostic}"
            );
            assert!(
                diagnostic.contains(&format!("boot sector specifies {root}")),
                "{diagnostic}"
            );
        }
    }
    let stat = parse_json_output(image.run(&flags, &["stat", "/", "--json"]));
    assert_eq!(stat["clus"], child);
    let nested = parse_json_output(image.run(&flags, &["ls", "/sub", "--json"]));
    assert_eq!(nested[0]["name"], "nested");
}

#[test]
fn cat_and_extract_read_one_stable_version_or_refuse_before_output() {
    let image = TestImage::new(&[(512, 32, b"old bytes")]);
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("member");
    fs::write(&output, b"existing output").unwrap();
    let extract = ["extract", "/marker", output.to_str().unwrap(), "--json"];
    let file = paladin_core::open_image_for_edit(&image.0).unwrap();
    let mut editor = RedSeaImage::mount(file, 512).unwrap();
    for flags in [&[][..], &["--offset", "512"][..]] {
        for result in [image.cat(flags), image.run(flags, &extract)] {
            assert!(!result.status.success());
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains("open for editing"));
        }
        assert_eq!(fs::read(&output).unwrap(), b"existing output");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    let root = editor.boot().root_clus;
    editor.delete_in(root, b"marker").unwrap();
    editor.add_file(b"marker", b"new contents").unwrap();
    drop_editor(editor);

    let _other_reader = paladin_core::open_image_for_stable_read(&image.0).unwrap();
    assert_payload(&image.cat(&[]), b"new contents");
    let report = parse_json_output(image.run(&[], &extract));
    assert_eq!(report["bytes_written"], 12);
    assert_eq!(fs::read(&output).unwrap(), b"new contents");
}
