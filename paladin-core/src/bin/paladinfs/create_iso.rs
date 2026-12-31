//! Standalone creation of RedSea, bootable TempleOS, and standard data ISOs.

use std::ffi::OsString;
use std::path::Path;

use paladin_core::iso::{
    DEFAULT_CAPACITY_MIB, MAX_CAPACITY_MIB, VOLUME_BYTE_OFFSET, create_bootable_iso,
    create_bootable_iso_with_capacity, create_data_iso, create_standard_iso,
};
use serde::Serialize;

use super::{CliResult, serialize_host_path, write_json_report};

pub(super) fn build_recipe(args: &[OsString]) -> CliResult {
    const USAGE: &str = "usage: paladinfs build-iso RECIPE.json OUTPUT [--replace] [--json]";
    if let [arg] = args
        && matches!(arg.to_str(), Some("--help" | "-h"))
    {
        println!("{USAGE}");
        return Ok(());
    }
    let mut paths = Vec::new();
    let mut json = false;
    let mut replace = false;
    for arg in args {
        match arg.to_str() {
            Some("--json") if !json => json = true,
            Some("--replace") if !replace => replace = true,
            Some(flag) if flag.starts_with('-') => return Err(USAGE.into()),
            _ => paths.push(Path::new(arg)),
        }
    }
    let &[recipe_path, output_path] = paths.as_slice() else {
        return Err(USAGE.into());
    };
    let recipe = paladin_core::iso::BootRecipe::load(recipe_path)?;
    recipe.build(output_path, replace)?;
    if json {
        write_json_report(&CreateIsoReport {
            kind: "bootable",
            output_path,
            volume_offset_bytes: Some(VOLUME_BYTE_OFFSET),
            volume_size_bytes: recipe.capacity_mib.map(|n| u64::from(n) * 1024 * 1024),
        })?;
    } else {
        eprintln!("built {}", output_path.display());
    }
    Ok(())
}

#[derive(Serialize)]
struct CreateIsoReport<'a> {
    kind: &'static str,
    #[serde(serialize_with = "serialize_host_path")]
    output_path: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume_offset_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume_size_bytes: Option<u64>,
}

pub(super) fn run(args: &[OsString]) -> CliResult {
    const USAGE: &str = "usage: paladinfs create-iso OUTPUT [--boot-from SOURCE_ISO] [--size-mib N] [--json]\n       paladinfs create-iso OUTPUT --from-folder DIRECTORY [--json]";
    enum Source<'a> {
        Boot(&'a Path),
        Folder(&'a Path),
    }
    if let [arg] = args
        && matches!(arg.to_str(), Some("-h" | "--help"))
    {
        println!("{USAGE}");
        println!("--size-mib sets the total RedSea volume capacity (1–{MAX_CAPACITY_MIB} MiB).");
        println!(
            "A blank volume defaults to {DEFAULT_CAPACITY_MIB} MiB. A bootable copy defaults to its source size and can only grow."
        );
        return Ok(());
    }
    let mut output_path = None;
    let mut size_mib = None;
    let mut source = None;
    let mut json = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--size-mib") if size_mib.is_none() => {
                size_mib = Some(
                    args.next()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<u32>().ok())
                        .filter(|n| (1..=MAX_CAPACITY_MIB).contains(n))
                        .ok_or_else(|| {
                            format!(
                                "--size-mib requires a whole number from 1 to {MAX_CAPACITY_MIB}"
                            )
                        })?,
                );
            }
            Some(flag @ ("--boot-from" | "--from-folder")) if source.is_none() => {
                let path = args
                    .next()
                    .filter(|s| !s.as_encoded_bytes().starts_with(b"-"))
                    .map(Path::new)
                    .ok_or_else(|| format!("{flag} requires a source path\n{USAGE}"))?;
                source = Some(if flag == "--boot-from" {
                    Source::Boot(path)
                } else {
                    Source::Folder(path)
                });
            }
            Some("--json") if !json => json = true,
            Some(flag) if flag.starts_with('-') => return Err(USAGE.into()),
            _ if output_path.is_none() => output_path = Some(Path::new(arg)),
            _ => return Err(USAGE.into()),
        }
    }
    let output_path = output_path.ok_or(USAGE)?;
    let (kind, result, capacity_mib) = match (source, size_mib) {
        (None, size) => {
            let capacity = size.unwrap_or(DEFAULT_CAPACITY_MIB);
            (
                "redsea",
                create_data_iso(output_path, capacity),
                Some(capacity),
            )
        }
        (Some(Source::Boot(path)), Some(capacity)) => (
            "bootable",
            create_bootable_iso_with_capacity(path, output_path, capacity),
            Some(capacity),
        ),
        (Some(Source::Boot(path)), None) => {
            ("bootable", create_bootable_iso(path, output_path), None)
        }
        (Some(Source::Folder(path)), None) => {
            ("standard", create_standard_iso(path, output_path), None)
        }
        (Some(Source::Folder(_)), Some(_)) => {
            return Err(format!("--from-folder determines the ISO size from its files and cannot be combined with --size-mib\n{USAGE}").into());
        }
    };
    result.map_err(|e| format!("create ISO {}: {e}", output_path.display()))?;
    if json {
        write_json_report(&CreateIsoReport {
            kind,
            output_path,
            volume_offset_bytes: capacity_mib.map(|_| VOLUME_BYTE_OFFSET),
            volume_size_bytes: capacity_mib.map(|capacity| u64::from(capacity) * 1024 * 1024),
        })
        .map_err(|e| format!("ISO created. Could not write the result to stdout: {e}"))?;
    } else {
        eprintln!("created {}", output_path.display());
    }
    Ok(())
}
