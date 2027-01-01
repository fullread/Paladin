//! Exercise ISO creation through the standalone command and mounted reader.

#[path = "support/stock_iso.rs"]
mod stock_iso;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use paladin_core::iso::{DEFAULT_CAPACITY_MIB, VOLUME_BYTE_OFFSET};
use paladin_core::verify::BootStatus;
use serde_json::{Value, json};

fn cli(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn json_output(dir: &Path, args: &[&str]) -> Value {
    let output = cli(dir, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn creates_redsea_isos_with_default_or_explicit_capacity() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for (args, size_mib) in [
        (
            &["create-iso", "default.iso", "--json"][..],
            DEFAULT_CAPACITY_MIB,
        ),
        (
            &["create-iso", "my data.iso", "--json", "--size-mib", "1"][..],
            1,
        ),
    ] {
        let name = args[1];
        let size_bytes = u64::from(size_mib) * 1024 * 1024;
        assert_eq!(
            json_output(dir, args),
            json!({
                "kind": "redsea", "output_path": name,
                "volume_offset_bytes": VOLUME_BYTE_OFFSET, "volume_size_bytes": size_bytes,
            })
        );
        assert_eq!(
            json_output(dir, &["--image", name, "volumes", "--json"]),
            json!([{
                "offset": VOLUME_BYTE_OFFSET, "size": size_bytes,
                "boot_status": "not_bootable", "boot_detail": BootStatus::NoLoader.detail(),
            }])
        );
        assert_eq!(
            json_output(dir, &["--image", name, "ls", "--json"]),
            json!([])
        );
    }
}

#[test]
fn creates_a_standard_data_iso_from_a_host_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("files")).unwrap();
    fs::write(dir.join("files/HELLO.TXT"), b"Paladin ISO CLI fixture").unwrap();
    assert_eq!(
        json_output(
            dir,
            &["create-iso", "--from-folder", "files", "host.iso", "--json"]
        ),
        json!({"kind": "standard", "output_path": "host.iso"})
    );
    let image = fs::read(dir.join("host.iso")).unwrap();
    assert_eq!(&image[16 * 2048 + 1..16 * 2048 + 6], b"CD001");
    let payload = b"Paladin ISO CLI fixture";
    assert!(image.windows(payload.len()).any(|bytes| bytes == payload));
}

fn native_boot_iso() -> Option<PathBuf> {
    stock_iso::path(false).map(|native| native.canonicalize().unwrap())
}

#[test]
fn copies_the_native_bootable_distribution_if_available() {
    let Some(native) = native_boot_iso() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_paladinfs"))
        .current_dir(tmp.path())
        .args(["create-iso", "copy.iso", "--boot-from"])
        .arg(&native)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        json!({"kind": "bootable", "output_path": "copy.iso"})
    );
    assert!(
        fs::read(native).unwrap() == fs::read(tmp.path().join("copy.iso")).unwrap(),
        "bootable ISO copy differs from the source"
    );
}

#[test]
fn resizes_a_bootable_distribution_and_reports_its_volume_capacity() {
    let Some(native) = native_boot_iso() else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::copy(&native, dir.join("source disc.iso")).unwrap();

    let size_bytes = 32 * 1024 * 1024;
    assert_eq!(
        json_output(
            dir,
            &[
                "create-iso",
                "--size-mib",
                "32",
                "larger.iso",
                "--json",
                "--boot-from",
                "source disc.iso"
            ]
        ),
        json!({"kind": "bootable", "output_path": "larger.iso",
            "volume_offset_bytes": VOLUME_BYTE_OFFSET, "volume_size_bytes": size_bytes})
    );
    assert_eq!(
        json_output(dir, &["--image", "larger.iso", "volumes", "--json"]),
        json!([{
            "offset": VOLUME_BYTE_OFFSET, "size": size_bytes,
            "boot_status": "bootable", "boot_detail": BootStatus::BootableIso.detail(),
        }])
    );
    let kernel = "/0000Boot/0000Kernel.BIN.C";
    assert_eq!(
        json_output(
            dir,
            &["--image", "source disc.iso", "cat", kernel, "--json"]
        ),
        json_output(dir, &["--image", "larger.iso", "cat", kernel, "--json"]),
    );
    let too_small = cli(
        dir,
        &[
            "create-iso",
            "small.iso",
            "--boot-from",
            "source disc.iso",
            "--size-mib",
            "1",
            "--json",
        ],
    );
    assert!(!too_small.status.success());
    assert!(too_small.stdout.is_empty());
    assert!(!dir.join("small.iso").exists());
    assert!(fs::read(native).unwrap() == fs::read(dir.join("source disc.iso")).unwrap());
}

#[test]
fn rejects_bad_arguments_sources_and_existing_destinations() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("occupied.iso"), b"keep this file").unwrap();
    for args in [
        &["create-iso", "occupied.iso", "--size-mib", "1"][..],
        &["create-iso", "bad.iso", "--size-mib", "0"],
        &["create-iso", "--size-mib", "4096", "bad.iso"],
        &["create-iso", "bad.iso", "--size-mib", "x"],
        &["create-iso", "bad.iso", "--size-mib"],
        &["create-iso", "bad.iso", "--json", "--json"],
        &[
            "create-iso",
            "bad.iso",
            "--size-mib",
            "1",
            "--size-mib",
            "2",
        ],
        &[
            "create-iso",
            "bad.iso",
            "--boot-from",
            "occupied.iso",
            "--from-folder",
            ".",
        ],
        &[
            "create-iso",
            "bad.iso",
            "--from-folder",
            ".",
            "--size-mib",
            "1",
        ],
        &["create-iso", "bad.iso", "--boot-from", "occupied.iso"],
        &["create-iso", "bad.iso", "--from-folder", "occupied.iso"],
        &["create-iso", "bad.iso", "--from-folder"],
        &["create-iso", "bad.iso", "extra.iso"],
        &["create-iso", "--json"],
    ] {
        let result = cli(dir, args);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert!(!dir.join("bad.iso").exists(), "{args:?}");
    }
    assert_eq!(
        fs::read(dir.join("occupied.iso")).unwrap(),
        b"keep this file"
    );
}
