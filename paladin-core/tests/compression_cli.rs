#[path = "support/legacy_filename.rs"]
mod legacy_filename;

use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};

use paladin_core::compression::{decompress, has_z_suffix, z_filename};
use paladin_core::{RedSeaFormatter, RedSeaImage};

fn cli(dir: &Path, args: &[impl AsRef<OsStr>]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn success(dir: &Path, args: &[&str]) -> Vec<u8> {
    let result = cli(dir, args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn json_report(dir: &Path, args: &[impl AsRef<OsStr>]) -> serde_json::Value {
    let output = cli(dir, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert!(output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[cfg(any(unix, windows))]
fn non_unicode_filename() -> (std::ffi::OsString, serde_json::Value) {
    use std::ffi::OsString;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bytes = vec![b'x', 0xff];
        let path = OsString::from_vec(bytes.clone());
        (path, serde_json::json!({ "Unix": bytes }))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let units = [u16::from(b'x'), 0xdfff];
        (
            OsString::from_wide(&units),
            serde_json::json!({ "Windows": units }),
        )
    }
}

#[cfg(any(unix, windows))]
#[test]
fn standalone_json_preserves_native_paths_that_cannot_be_utf8_strings() {
    let (name, expected_path) = non_unicode_filename();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("empty"), []).unwrap();
    let packed = json_report(
        dir,
        &[
            OsStr::new("compress"),
            OsStr::new("empty"),
            OsStr::new("--json"),
            &name,
            OsStr::new("--max-bytes"),
            OsStr::new("3"),
        ],
    );
    assert_eq!(
        packed,
        serde_json::json!({
            "input_path": "empty", "output_path": expected_path,
            "input_size_bytes": 0, "output_size_bytes": 17,
        })
    );
    let unpacked = json_report(
        dir,
        &[
            OsStr::new("decompress"),
            &name,
            OsStr::new("restored"),
            OsStr::new("--json"),
            OsStr::new("--skip-bytes"),
            OsStr::new("1"),
        ],
    );
    assert_eq!(
        unpacked,
        serde_json::json!({
            "input_path": expected_path, "output_path": "restored",
            "input_size_bytes": 17, "output_size_bytes": 0,
        })
    );
    assert!(fs::read(dir.join("restored")).unwrap().is_empty());
}

#[test]
fn standalone_json_reports_the_supplied_paths_and_actual_file_lengths() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = "./notes Δ.txt";
    let archive = "sub dir/notes Δ.txt.Z";
    let destination = "./--json";
    let plain = b"binary data\0\xff\n".repeat(600);
    fs::create_dir(dir.join("sub dir")).unwrap();
    fs::write(dir.join(source), &plain).unwrap();
    fs::write(dir.join(archive), b"previous archive").unwrap();

    let packed = json_report(dir, &["compress", source, archive, "--json"]);
    let stored = fs::read(dir.join(archive)).unwrap();
    assert_eq!(decompress(&stored).unwrap(), plain);
    assert!(stored.len() < plain.len());
    assert_eq!(
        packed,
        serde_json::json!({
            "input_path": source,
            "output_path": archive,
            "input_size_bytes": plain.len(),
            "output_size_bytes": stored.len(),
        })
    );

    let archive_path = packed["output_path"].as_str().unwrap();
    let expanded = json_report(dir, &["decompress", "--json", archive_path, destination]);
    assert_eq!(
        expanded,
        serde_json::json!({
            "input_path": archive,
            "output_path": destination,
            "input_size_bytes": stored.len(),
            "output_size_bytes": plain.len(),
        })
    );
    assert_eq!(fs::read(dir.join(destination)).unwrap(), plain);
}

#[test]
fn standalone_compress_archives_only_the_selected_host_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = "./--skip-bytes";
    let dest = "packed Δ.Z";
    let plain = b"first\0second\xff".repeat(256);
    fs::write(dir.join(source), &plain).unwrap();

    for (flags, expected) in [
        (&["--max-bytes", "4"][..], &plain[..4]),
        (&["--skip-bytes", "513"][..], &plain[513..]),
        (
            &["--max-bytes", "21", "--skip-bytes", "510"][..],
            &plain[510..531],
        ),
        (
            &["--skip-bytes", "1", "--max-bytes", "18446744073709551615"][..],
            &plain[1..],
        ),
        (&["--max-bytes", "0"][..], &plain[..0]),
        (&["--skip-bytes", "18446744073709551615"][..], &plain[..0]),
    ] {
        fs::write(dir.join(dest), b"old archive").unwrap();
        let mut args = vec!["compress", "--json", source];
        args.extend_from_slice(flags);
        args.push(dest);
        let report = json_report(dir, &args);
        let archive = fs::read(dir.join(dest)).unwrap();
        assert_eq!(decompress(&archive).unwrap(), expected, "{args:?}");
        if expected.is_empty() {
            assert_eq!(archive.len(), 17);
        }
        assert_eq!(
            report,
            serde_json::json!({
                "input_path": source, "output_path": dest,
                "input_size_bytes": expected.len(), "output_size_bytes": archive.len(),
            }),
            "{args:?}"
        );
    }

    let result = cli(
        dir,
        &[
            "compress",
            "--skip-bytes",
            "3",
            source,
            dest,
            "--max-bytes",
            "2",
        ],
    );
    assert!(result.status.success());
    assert!(result.stdout.is_empty());
    let archive = fs::read(dir.join(dest)).unwrap();
    assert_eq!(decompress(&archive).unwrap(), plain[3..5]);
    assert_eq!(
        String::from_utf8(result.stderr).unwrap().trim_end(),
        format!("wrote {} bytes to {dest}", archive.len())
    );
    assert_eq!(fs::read(dir.join(source)).unwrap(), plain);
}

#[test]
fn standalone_decompress_saves_the_selected_expanded_range() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = b"range\0\xff".repeat(4_096);
    let archive = paladin_core::compression::compress(&plain).unwrap();
    assert!(archive.len() < plain.len());
    let source = "./notes Δ.Z";
    let dest = "./--max-bytes";
    fs::write(dir.join(source), &archive).unwrap();

    for (flags, expected) in [
        (&["--max-bytes", "5"][..], &plain[..5]),
        (&["--skip-bytes", "513"][..], &plain[513..]),
        (
            &["--max-bytes", "7", "--skip-bytes", "510"][..],
            &plain[510..517],
        ),
        (
            &["--skip-bytes", "1", "--max-bytes", "18446744073709551615"][..],
            &plain[1..],
        ),
        (&["--max-bytes", "0"][..], &plain[..0]),
        (&["--skip-bytes", "18446744073709551615"][..], &plain[..0]),
    ] {
        fs::write(dir.join(dest), b"replace this").unwrap();
        let mut args = vec!["decompress", "--json", source];
        args.extend_from_slice(flags);
        args.push(dest);
        let report = json_report(dir, &args);
        assert_eq!(fs::read(dir.join(dest)).unwrap(), expected, "{args:?}");
        assert_eq!(
            report,
            serde_json::json!({
                "input_path": source, "output_path": dest,
                "input_size_bytes": archive.len(), "output_size_bytes": expected.len(),
            })
        );
    }
    let result = cli(
        dir,
        &[
            "decompress",
            "--skip-bytes",
            "3",
            source,
            dest,
            "--max-bytes",
            "2",
        ],
    );
    assert!(result.status.success());
    assert!(result.stdout.is_empty());
    assert_eq!(
        String::from_utf8(result.stderr).unwrap().trim_end(),
        format!("wrote 2 bytes to {dest}")
    );
    assert_eq!(fs::read(dir.join(dest)).unwrap(), plain[3..5]);

    for flags in [
        &["--skip-bytes"][..],
        &["--max-bytes", "-1"],
        &["--skip-bytes", "1.5"],
        &["--max-bytes", "18446744073709551616"],
        &["--max-bytes", "2", "--max-bytes", "3"],
        &["--skip-bytes", "1", "--skip-bytes", "2"],
    ] {
        let mut args = vec!["decompress", "--json", source, dest];
        args.extend_from_slice(flags);
        let result = cli(dir, &args);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        assert!(!result.stderr.is_empty());
        assert_eq!(fs::read(dir.join(dest)).unwrap(), plain[3..5]);
    }
    assert_eq!(fs::read(dir.join(source)).unwrap(), archive);
}

#[test]
fn standalone_json_rejects_invalid_arguments_and_archives_before_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("source"), b"invalid archive").unwrap();
    fs::write(dir.join("output"), b"keep this").unwrap();
    fs::write(dir.join("--json"), b"keep flag file").unwrap();
    for args in [
        &["compress", "--json", "source", "output", "--json"][..],
        &["compress", ".", "output", "--max-bytes", "0", "--json"],
        &["compress", "source", "output", "--skip-bytes"],
        &[
            "compress",
            "source",
            "output",
            "--skip-bytes",
            "18446744073709551616",
        ],
        &["compress", "source", "output", "--max-bytes", "-1"],
        &[
            "compress",
            "source",
            "output",
            "--max-bytes",
            "2",
            "--max-bytes",
            "3",
        ],
        &[
            "compress",
            "source",
            "output",
            "--skip-bytes",
            "1",
            "--skip-bytes",
            "2",
        ],
        &["decompress", "--json", "source", "output", "extra"],
        &["decompress", "source", "output", "--json"],
        &["compress", "--json", "source", "source"],
        &["compress", "source", "--json"],
        &["compress", "--json", "output"],
    ] {
        let result = cli(dir, args);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert!(!result.stderr.is_empty(), "{args:?}");
        assert_eq!(fs::read(dir.join("output")).unwrap(), b"keep this");
        assert_eq!(fs::read(dir.join("source")).unwrap(), b"invalid archive");
        assert_eq!(fs::read(dir.join("--json")).unwrap(), b"keep flag file");
    }
}

#[test]
fn host_archives_round_trip_and_failed_conversions_preserve_files() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let plain = b"\xff\x02\0example\n".repeat(900);
    fs::write(dir.join("source"), &plain).unwrap();
    for args in [
        ["compress", "source", "archive"],
        ["decompress", "archive", "expanded"],
    ] {
        let output = cli(dir, &args);
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        let len = fs::metadata(dir.join(args[2])).unwrap().len();
        assert_eq!(
            String::from_utf8(output.stderr).unwrap().trim_end(),
            format!("wrote {len} bytes to {}", args[2])
        );
    }
    assert_eq!(fs::read(dir.join("expanded")).unwrap(), plain);

    // The decoder can emit output before discovering a short final code.
    // That partial expansion must never replace the destination.
    let mut truncated = fs::read(dir.join("archive")).unwrap();
    truncated.pop();
    let stored_size = i64::try_from(truncated.len()).unwrap();
    truncated[..8].copy_from_slice(&stored_size.to_le_bytes());
    fs::write(dir.join("truncated"), truncated).unwrap();
    let prefix = json_report(
        dir,
        &[
            "decompress",
            "truncated",
            "preview",
            "--skip-bytes",
            "1",
            "--max-bytes",
            "3",
            "--json",
        ],
    );
    assert_eq!(fs::read(dir.join("preview")).unwrap(), plain[1..4]);
    assert_eq!(prefix["input_size_bytes"], stored_size);
    assert_eq!(prefix["output_size_bytes"], 3);
    fs::write(dir.join("previous"), b"keep this").unwrap();
    assert!(
        !cli(dir, &["decompress", "truncated", "previous"])
            .status
            .success()
    );
    let to_eof = cli(
        dir,
        &[
            "decompress",
            "truncated",
            "previous",
            "--json",
            "--skip-bytes",
            "1",
        ],
    );
    assert!(!to_eof.status.success());
    assert!(to_eof.stdout.is_empty());
    assert!(!to_eof.stderr.is_empty());
    assert_eq!(fs::read(dir.join("previous")).unwrap(), b"keep this");

    fs::hard_link(dir.join("source"), dir.join("alias")).unwrap();
    assert!(!cli(dir, &["compress", "source", "alias"]).status.success());
    let alias = cli(
        dir,
        &["compress", "source", "alias", "--json", "--max-bytes", "0"],
    );
    assert!(!alias.status.success());
    assert!(alias.stdout.is_empty());
    assert_eq!(fs::read(dir.join("source")).unwrap(), plain);
    assert!(
        !cli(dir, &["decompress", "source", "expanded"])
            .status
            .success()
    );
    assert_eq!(fs::read(dir.join("expanded")).unwrap(), plain);
    assert!(
        !cli(dir, &["decompress", "archive", "archive"])
            .status
            .success()
    );
    let archive = fs::read(dir.join("archive")).unwrap();
    let alias = cli(
        dir,
        &[
            "decompress",
            "archive",
            "archive",
            "--max-bytes",
            "0",
            "--json",
        ],
    );
    assert!(!alias.status.success());
    assert!(alias.stdout.is_empty());
    assert_eq!(fs::read(dir.join("archive")).unwrap(), archive);
}

fn create_image(dir: &Path) -> RedSeaImage<File> {
    let mut file = File::create_new(dir.join("redsea.img")).unwrap();
    file.set_len(64 * 512).unwrap();
    RedSeaFormatter::format(&mut file, 64, 0, 0).unwrap();
    RedSeaImage::mount(file, 0).unwrap()
}

#[test]
fn cat_json_reports_the_resolved_path_and_exact_stored_or_expanded_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = b"\xfb\xff\0A\n";
    // A stored-mode TempleOS archive with a 17-byte header and a five-byte payload.
    let archive = b"\x16\0\0\0\0\0\0\0\x05\0\0\0\0\0\0\0\x01\xfb\xff\0A\n";
    let source = "My docs//note\"1.BIN.Z/";
    let resolved = "/My docs/note\"1.BIN.Z";
    {
        let mut image = create_image(dir);
        let docs = image.mkdir(b"My docs").unwrap();
        image.add_file_in(docs, b"note-1.BIN.Z", archive).unwrap();
        legacy_filename::patch(&mut image, docs, b"note-1.BIN.Z", b"note\"1.BIN.Z");
        image.add_file(b"--json", b"").unwrap();
        image.add_file(b"--skip-bytes", b"").unwrap();
        image.add_file(b"--decompress", archive).unwrap();
    }
    let base = ["--image", "redsea.img", "cat"];
    for (args, bytes, base64) in [
        (
            &["--json", source][..],
            archive.as_slice(),
            "FgAAAAAAAAAFAAAAAAAAAAH7/wBBCg==",
        ),
        (
            &[source, "--json", "--decompress"][..],
            plain.as_slice(),
            "+/8AQQo=",
        ),
        (
            &["--decompress", source, "--json"][..],
            plain.as_slice(),
            "+/8AQQo=",
        ),
    ] {
        let report = json_report(dir, &[&base[..], args].concat());
        assert_eq!(
            report,
            serde_json::json!({
                "source_path": resolved, "byte_count": bytes.len(), "contents_base64": base64,
            })
        );
    }
    for (args, bytes) in [
        (&[source][..], archive.as_slice()),
        (&[source, "--decompress"][..], plain.as_slice()),
        (&["--decompress"][..], archive.as_slice()),
        (&["--decompress", "--decompress"][..], plain.as_slice()),
    ] {
        let output = cli(dir, &[&base[..], args].concat());
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout, bytes);
    }
    let empty = json_report(dir, &["--image", "redsea.img", "cat", "/--json", "--json"]);
    assert_eq!(
        empty,
        serde_json::json!({"source_path": "/--json", "byte_count": 0, "contents_base64": ""})
    );
    let empty = json_report(
        dir,
        &[&base[..], &["/--skip-bytes", "--skip-bytes", "5", "--json"]].concat(),
    );
    assert_eq!(
        empty,
        serde_json::json!({"source_path": "/--skip-bytes", "byte_count": 0, "contents_base64": ""})
    );
}

#[test]
fn cat_returns_exact_stored_and_expanded_ranges_in_raw_and_json_output() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = [0xfb, 0xff, 0x00].repeat(16_384);
    let archive = paladin_core::compression::compress(&plain).unwrap();
    assert!(archive.len() > 517);
    assert!(archive.len() < plain.len());
    create_image(dir)
        .add_file(b"--max-bytes", &archive)
        .unwrap();

    for (expand, bytes) in [(false, archive.as_slice()), (true, plain.as_slice())] {
        let length = bytes.len() as u64;
        for (skip, limit) in [
            (None, Some(0)),
            (None, Some(2)),
            (None, Some(517)),
            (None, Some(length)),
            (None, Some(u64::MAX)),
            (Some(0), None),
            (Some(513), None),
            (Some(511), Some(5)),
            (Some(113), Some(0)),
            (Some(length - 1), Some(u64::MAX)),
            (Some(length), None),
            (Some(length + 1), Some(1)),
            (Some(u64::MAX), Some(u64::MAX)),
        ] {
            let start = skip.unwrap_or(0).min(length) as usize;
            let suffix = &bytes[start..];
            let count = limit.unwrap_or(u64::MAX).min(suffix.len() as u64) as usize;
            let expected = &suffix[..count];
            let skip_arg = skip.map(|n| n.to_string());
            let limit_arg = limit.map(|n| n.to_string());
            let mut args = vec!["--image", "redsea.img", "cat"];
            if let Some(n) = limit_arg.as_deref() {
                args.extend(["--max-bytes", n]);
            }
            args.push("/--max-bytes");
            if let Some(n) = skip_arg.as_deref() {
                args.extend(["--skip-bytes", n]);
            }
            if expand {
                args.push("--decompress");
            }
            assert_eq!(success(dir, &args), expected, "{args:?}");

            args.insert(3, "--json");
            assert_eq!(
                json_report(dir, &args),
                serde_json::json!({
                    "source_path": "/--max-bytes",
                    "byte_count": count,
                    "contents_base64": STANDARD.encode(expected),
                }),
                "{args:?}"
            );
        }
    }
}

#[test]
fn cat_json_validates_large_expansions_before_writing_stdout() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = [0xfb, 0xff, 0x00].repeat(32_768);
    let mut archive = paladin_core::compression::compress(&plain).unwrap();
    {
        let mut image = create_image(dir);
        image.add_file(b"valid.BIN.Z", &archive).unwrap();
        // The final trailing byte is rejected only after all the content has decoded.
        archive.push(0xff);
        let size = i64::try_from(archive.len()).unwrap();
        archive[..8].copy_from_slice(&size.to_le_bytes());
        image.add_file(b"invalid.BIN.Z", &archive).unwrap();
        image.add_file(b"bad-header", b"not an archive").unwrap();
    }
    let args = ["--image", "redsea.img", "cat"];
    let report = json_report(
        dir,
        &[&args[..], &["--json", "--decompress", "valid.BIN.Z"]].concat(),
    );
    assert_eq!(
        report,
        serde_json::json!({
            "source_path": "/valid.BIN.Z",
            "byte_count": plain.len(),
            "contents_base64": "+/8A".repeat(32_768),
        })
    );
    let prefix = json_report(
        dir,
        &[
            &args[..],
            &[
                "invalid.BIN.Z",
                "--decompress",
                "--json",
                "--max-bytes",
                "2",
            ],
        ]
        .concat(),
    );
    assert_eq!(
        prefix,
        serde_json::json!({"source_path": "/invalid.BIN.Z", "byte_count": 2, "contents_base64": "+/8="}),
    );
    let middle = json_report(
        dir,
        &[
            &args[..],
            &[
                "--skip-bytes",
                "1",
                "invalid.BIN.Z",
                "--json",
                "--decompress",
                "--max-bytes",
                "2",
            ],
        ]
        .concat(),
    );
    assert_eq!(
        middle,
        serde_json::json!({"source_path": "/invalid.BIN.Z", "byte_count": 2, "contents_base64": "/wA="}),
    );
    for operands in [
        &["invalid.BIN.Z", "--decompress", "--json"][..],
        &[
            "invalid.BIN.Z",
            "--decompress",
            "--max-bytes",
            "98304",
            "--json",
        ],
        &[
            "invalid.BIN.Z",
            "--decompress",
            "--max-bytes",
            "98305",
            "--json",
        ],
        &["bad-header", "--decompress", "--max-bytes", "0", "--json"],
        &[
            "invalid.BIN.Z",
            "--decompress",
            "--skip-bytes",
            "2",
            "--max-bytes",
            "98302",
            "--json",
        ],
        &[
            "invalid.BIN.Z",
            "--decompress",
            "--skip-bytes",
            "98305",
            "--max-bytes",
            "0",
            "--json",
        ],
        &["valid.BIN.Z", "--skip-bytes"],
        &["valid.BIN.Z", "--skip-bytes", "--json"],
        &["valid.BIN.Z", "--skip-bytes", "-1"],
        &["valid.BIN.Z", "--skip-bytes", "1.5"],
        &["valid.BIN.Z", "--skip-bytes", "18446744073709551616"],
        &["--skip-bytes", "0", "valid.BIN.Z", "--skip-bytes", "0"],
        &["missing", "--max-bytes", "0"],
        &["/", "--max-bytes", "0"],
        &["valid.BIN.Z", "--max-bytes"],
        &["valid.BIN.Z", "--max-bytes", "--json"],
        &["valid.BIN.Z", "--max-bytes", "-1"],
        &["valid.BIN.Z", "--max-bytes", "1.5"],
        &["valid.BIN.Z", "--max-bytes", "18446744073709551616"],
        &["--max-bytes", "2", "valid.BIN.Z", "--max-bytes", "2"],
        &["missing", "--json"],
        &["/", "--json"],
        &["--json"],
        &["--json", "valid.BIN.Z", "--json"],
        &["--json", "valid.BIN.Z", "--decompress", "--decompress"],
        &["valid.BIN.Z", "--json", "extra"],
    ] {
        let output = cli(dir, &[&args[..], operands].concat());
        assert!(!output.status.success(), "{operands:?}");
        assert!(output.stdout.is_empty(), "{operands:?}");
        assert!(!output.stderr.is_empty(), "{operands:?}");
    }
}

#[test]
fn extract_json_reports_the_resolved_member_and_bytes_written_in_both_modes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = b"repeated\x00\xffbytes\n".repeat(100);
    let archive = paladin_core::compression::compress(&plain).unwrap();
    assert!(archive.len() < plain.len());
    let source = "My folder//note\"1.TXT.Z/";
    let resolved = "/My folder/note\"1.TXT.Z";
    {
        let mut image = create_image(dir);
        let folder = image.mkdir(b"My folder").unwrap();
        image
            .add_file_in(folder, b"note-1.TXT.Z", &archive)
            .unwrap();
        legacy_filename::patch(&mut image, folder, b"note-1.TXT.Z", b"note\"1.TXT.Z");
    }

    let stored = "./copy Δ.Z";
    let report = json_report(
        dir,
        &["--image", "redsea.img", "extract", source, stored, "--json"],
    );
    assert_eq!(fs::read(dir.join(stored)).unwrap(), archive);
    assert_eq!(
        report,
        serde_json::json!({
            "source_path": resolved, "output_path": stored, "bytes_written": archive.len(),
        })
    );

    let output = "./--json";
    for flags_and_paths in [
        ["--json", source, "--decompress", output],
        [source, output, "--decompress", "--json"],
    ] {
        let mut args = vec!["--image", "redsea.img", "extract"];
        args.extend(flags_and_paths);
        let report = json_report(dir, &args);
        assert_eq!(fs::read(dir.join(output)).unwrap(), plain);
        assert_eq!(
            report,
            serde_json::json!({
                "source_path": resolved, "output_path": output, "bytes_written": plain.len(),
            })
        );
    }
}

#[cfg(any(unix, windows))]
#[test]
fn extract_json_preserves_the_native_output_path_for_an_empty_expansion() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    create_image(dir)
        .add_file(
            b"--json",
            &paladin_core::compression::compress(&[]).unwrap(),
        )
        .unwrap();
    let (name, expected_path) = non_unicode_filename();
    let args = [
        OsStr::new("--image"),
        OsStr::new("redsea.img"),
        OsStr::new("extract"),
        OsStr::new("/--json"),
        OsStr::new("--json"),
        &name,
        OsStr::new("--skip-bytes"),
        OsStr::new("1"),
        OsStr::new("--decompress"),
    ];
    let report = json_report(dir, &args);
    assert!(fs::read(dir.join(name)).unwrap().is_empty());
    assert_eq!(
        report,
        serde_json::json!({
            "source_path": "/--json", "output_path": expected_path, "bytes_written": 0,
        })
    );
}

#[test]
fn extract_writes_the_selected_stored_or_expanded_range() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = [0xfb, 0xff, 0x00].repeat(16_384);
    let archive = paladin_core::compression::compress(&plain).unwrap();
    assert!(archive.len() > 518);
    create_image(dir)
        .add_file(b"sample.BIN.Z", &archive)
        .unwrap();
    let dest = "./--max-bytes";

    for (expand, bytes) in [(false, archive.as_slice()), (true, plain.as_slice())] {
        for (flags, expected) in [
            (&["--max-bytes", "3"][..], &bytes[..3]),
            (&["--skip-bytes", "511"][..], &bytes[511..]),
            (
                &["--max-bytes", "7", "--skip-bytes", "511"][..],
                &bytes[511..518],
            ),
            (&["--skip-bytes", "1", "--max-bytes", "0"][..], &bytes[..0]),
            (&["--skip-bytes", "18446744073709551615"][..], &bytes[..0]),
        ] {
            fs::write(dir.join(dest), b"replace this").unwrap();
            let mut args = vec!["--image", "redsea.img", "extract", "sample.BIN.Z"];
            args.extend_from_slice(flags);
            args.extend([dest, "--json"]);
            if expand {
                args.push("--decompress");
            }
            let report = json_report(dir, &args);
            assert_eq!(fs::read(dir.join(dest)).unwrap(), expected, "{args:?}");
            assert_eq!(
                report,
                serde_json::json!({
                    "source_path": "/sample.BIN.Z", "output_path": dest, "bytes_written": expected.len(),
                })
            );
        }
    }

    let output = cli(
        dir,
        &[
            "--image",
            "redsea.img",
            "extract",
            "--decompress",
            "--skip-bytes",
            "7",
            "sample.BIN.Z",
            dest,
            "--max-bytes",
            "2",
        ],
    );
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        format!("wrote 2 bytes to {dest}")
    );
    assert_eq!(fs::read(dir.join(dest)).unwrap(), &plain[7..9]);
}

#[test]
fn extract_json_reports_failures_on_stderr_and_preserves_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let plain = b"abc".repeat(8192);
    let mut corrupt = paladin_core::compression::compress(&plain).unwrap();
    // The extra byte is rejected only after all of the expanded bytes are decoded.
    corrupt.push(0xff);
    let stored_size = i64::try_from(corrupt.len()).unwrap();
    corrupt[..8].copy_from_slice(&stored_size.to_le_bytes());
    {
        let mut image = create_image(dir);
        image.add_file(b"member", b"invalid archive").unwrap();
        image.add_file(b"bad-tail", &corrupt).unwrap();
    }
    let before = fs::read(dir.join("redsea.img")).unwrap();
    let short = json_report(
        dir,
        &[
            "--image",
            "redsea.img",
            "extract",
            "bad-tail",
            "out",
            "--decompress",
            "--skip-bytes",
            "1",
            "--max-bytes",
            "3",
            "--json",
        ],
    );
    assert_eq!(short["bytes_written"], 3);
    assert_eq!(fs::read(dir.join("out")).unwrap(), &plain[1..4]);
    fs::write(dir.join("out"), b"existing data").unwrap();
    for flags_and_paths in [
        &["member", "out", "--decompress", "--json"][..],
        &[
            "member",
            "out",
            "--decompress",
            "--max-bytes",
            "0",
            "--json",
        ],
        &[
            "bad-tail",
            "out",
            "--decompress",
            "--skip-bytes",
            "1",
            "--json",
        ],
        &[
            "bad-tail",
            "out",
            "--decompress",
            "--skip-bytes",
            "24576",
            "--max-bytes",
            "0",
            "--json",
        ],
        &["member", "out", "--max-bytes", "-2", "--json"],
        &["member", "out", "--skip-bytes", "--json"],
        &["member", "out", "--skip-bytes", "1", "--skip-bytes", "2"],
        &["member", "out", "--max-bytes", "1", "--max-bytes", "2"],
        &["missing", "out", "--json"],
        &["member", "redsea.img", "--json"],
        &[
            "member",
            "redsea.img",
            "--skip-bytes",
            "99",
            "--max-bytes",
            "0",
            "--json",
        ],
        &["--json", "member", "out", "--json"],
        &["member", "--decompress", "out", "--decompress", "--json"],
        &["member", "--json"],
        &["member", "out", "--json", "extra"],
    ] {
        let mut args = vec!["--image", "redsea.img", "extract"];
        args.extend_from_slice(flags_and_paths);
        let output = cli(dir, &args);
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
        assert_eq!(fs::read(dir.join("out")).unwrap(), b"existing data");
        assert_eq!(fs::read(dir.join("redsea.img")).unwrap(), before);
        assert!(!dir.join("--json").exists());
    }
}

#[test]
fn native_image_files_can_be_copied_and_exported_in_both_forms() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut image = create_image(dir);
    let root = image.boot().root_clus;
    let plain = b"print this line\n".repeat(60);
    for name in [b"notes.TXT".as_slice(), b"notes.Z", b"README", b"test.hc.z"] {
        assert!(!has_z_suffix(name));
        assert!(has_z_suffix(&z_filename(name)));
        assert!(
            image
                .add_compressed_file_in_with_parent(root, name, &plain)
                .is_err()
        );
    }
    assert_eq!(z_filename(b"README"), b"README..Z");
    assert_eq!(z_filename(b"notes.TXT.Z"), b"notes.TXT.Z");
    let root = image
        .add_compressed_file_in_with_parent(root, b"notes.TXT.Z", &plain)
        .unwrap();
    image
        .copy_file_in(root, b"notes.TXT.Z", root, b"copy.TXT.Z")
        .unwrap();
    let original = image.stat("/notes.TXT.Z").unwrap();
    let copy = image.stat("/copy.TXT.Z").unwrap();
    assert!(original.attr.is_compressed());
    assert_eq!(copy.attr, original.attr);
    assert_ne!(copy.clus, original.clus);
    let archive = image.read_file(&copy).unwrap();
    assert_eq!(copy.size, i64::try_from(archive.len()).unwrap());
    assert_eq!(decompress(&archive).unwrap(), plain);
    image.add_file(b"imported.TXT.Z", &archive).unwrap();
    assert!(image.stat("/imported.TXT.Z").unwrap().attr.is_compressed());
    assert_eq!(image.open("/imported.TXT.Z").unwrap(), archive);
    drop(image);

    assert_eq!(
        success(dir, &["--image", "redsea.img", "cat", "/notes.TXT.Z"]),
        archive
    );
    assert_eq!(
        success(
            dir,
            &[
                "--image",
                "redsea.img",
                "cat",
                "/copy.TXT.Z",
                "--decompress"
            ]
        ),
        plain
    );
    let stored = cli(
        dir,
        &["--image", "redsea.img", "extract", "/notes.TXT.Z", "output"],
    );
    assert!(stored.status.success());
    assert!(stored.stdout.is_empty());
    assert_eq!(
        String::from_utf8(stored.stderr).unwrap().trim_end(),
        format!("wrote {} bytes to output", archive.len()),
    );
    assert_eq!(fs::read(dir.join("output")).unwrap(), archive);
    success(
        dir,
        &[
            "--image",
            "redsea.img",
            "extract",
            "/notes.TXT.Z",
            "output",
            "--decompress",
        ],
    );
    assert_eq!(fs::read(dir.join("output")).unwrap(), plain);
    assert!(
        !cli(
            dir,
            &[
                "--image",
                "redsea.img",
                "extract",
                "/copy.TXT.Z",
                "redsea.img",
                "--decompress"
            ]
        )
        .status
        .success()
    );
    assert_eq!(
        success(dir, &["--image", "redsea.img", "cat", "/copy.TXT.Z"]),
        archive
    );
}
