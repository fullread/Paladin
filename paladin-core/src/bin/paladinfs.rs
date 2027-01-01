//! Create disc images, inspect RedSea volumes, and convert TempleOS .Z archives.
//!
//! With an image, compression and decompression replace a live file in its
//! directory. Standalone conversion reads a host file and writes a separate
//! output. Inspection commands open the image read-only.
//!
//! Run `paladinfs --help` for all commands and flags.
//!
//! ```text
//!   paladinfs build-iso <recipe> <output> [--replace] [--json]
//!   paladinfs create-iso <output> [--boot-from <iso>] [--size-mib N] [--json]
//!   paladinfs create-iso <output> --from-folder <dir> [--json]
//!   paladinfs compress <input> <output> [--skip-bytes N] [--max-bytes N] [--json]
//!   paladinfs decompress <input> <output> [--skip-bytes N] [--max-bytes N] [--json]
//!   paladinfs --image <file> [--offset <bytes>] [--path-bytes] <subcommand> [args...]
//!   paladinfs --image <file> --path-bytes stat '[47,255]' --json
//!
//! Subcommands:
//!   space [--json]    Show volume capacity, free space and largest free run.
//!   verify [--json]   Check live allocations, directory links and boot records.
//!   compress <path> [--skip-bytes N] [--max-bytes N] [--json]   Replace a file with an archive of the selected stored bytes.
//!   decompress <path> [--skip-bytes N] [--max-bytes N] [--json] Replace an archive with the selected expanded bytes.
//!   volumes [--json] List each detected volume's byte offset, size and boot status.
//!   info [--json]    Print the selected volume's boot sector fields and bootability.
//!   stat <path> [--include-deleted] [--deleted-only] [--json]  Show one file or directory entry's metadata.
//!   find <pattern> [--under PATH] [--min-depth N] [--max-depth N]
//!                  [--min-size BYTES] [--max-size BYTES] [--has-attr FLAGS] [--lacks-attr FLAGS]
//!                  [--modified-on DATE] [--modified-between START_DATE END_DATE]
//!                  [--modified-after TIME] [--modified-before TIME] [--modified-set] [--modified-unset]
//!                  [--type file|dir] [--include-deleted] [--deleted-only] [--ignore-case] [--json]
//!                    Search for matching entry names.
//!   ls [path] [--include-deleted] [--deleted-only] [--json]  List directory entries. Default path is "/".
//!   cat <path> [--decompress] [--skip-bytes N] [--max-bytes N] [--json]  Write stored or expanded bytes to stdout.
//!   extract <path> <output> [--decompress] [--skip-bytes N] [--max-bytes N] [--json]
//!                    Export a range of stored or expanded bytes to a host file.
//!   tree [path] [--include-deleted] [--deleted-only] [--json]  Recursive directory tree. Default path is "/".
//!
//! Example:
//!   paladinfs --image Tos_distro_2017.11.20_19-52.iso ls /Kernel/BlkDev
//! ```

#[path = "paladinfs/create_iso.rs"]
mod create_iso;
use paladin_core::search::matches_name;
use paladin_core::walk::{WalkEvent, WalkOptions, read_children};

use std::borrow::Cow;
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write;
use std::ops::RangeInclusive;
use std::path::Path;
use std::process::ExitCode;

use base64::engine::general_purpose::STANDARD;
use base64::write::EncoderWriter;
use paladin_core::attr::raw;
use paladin_core::compression;
use paladin_core::verify::{BootStatus, boot_status};
use paladin_core::{
    BootSector, CDateTime, DirEntry, EntryVisibility, FileConversion, RedSeaImage, SECTOR_SIZE,
    detect_volumes,
};
use serde::{Serialize, Serializer};

type CliResult = std::result::Result<(), Box<dyn Error>>;

const HELP_TEXT: &str = "\
paladinfs — RedSea image tools and TempleOS .Z conversion (Paladin project)

USAGE:
    paladinfs build-iso <RECIPE.json> <OUTPUT> [--replace] [--json]
    paladinfs create-iso <OUTPUT> [--boot-from <SOURCE_ISO>] [--size-mib N] [--json]
    paladinfs create-iso <OUTPUT> --from-folder <DIRECTORY> [--json]
    paladinfs compress <INPUT> <OUTPUT> [--skip-bytes N] [--max-bytes N] [--json]
    paladinfs decompress <INPUT> <OUTPUT> [--skip-bytes N] [--max-bytes N] [--json]
    paladinfs --image <FILE> volumes [--json]
    paladinfs --image <FILE> [--offset <BYTES>] compress <PATH> [--skip-bytes N] [--max-bytes N] [--json]
    paladinfs --image <FILE> [--offset <BYTES>] decompress <PATH> [--skip-bytes N] [--max-bytes N] [--json]
    paladinfs --image <FILE> [--offset <BYTES>] [--path-bytes] <COMMAND> [ARGS]

FLAGS:
    --image <FILE>    File containing a RedSea volume, such as an ISO or raw disk image.
    --offset <BYTES>  Mount at this byte offset (decimal or 0x-prefixed hex).
                      Omit this flag for automatic detection. The volumes command rejects --offset.
                      Multiple matches are listed on stderr.
    --path-bytes      Read the in-image PATH argument as a JSON array of bytes (0–255).
                      Place this flag before stat, ls, tree, cat, extract, compress,
                      decompress, or find (for its --under PATH). Host paths and search
                      patterns use their usual syntax. Live and deleted records can share
                      the same find --json path_bytes. cat and extract read the live file.
                      stat --deleted-only selects the first matching tombstone in disk order.
                      For non-UTF-8 paths, cat and extract JSON include source_path_bytes.
                      In-image conversion JSON adds original_path_bytes for a non-UTF-8 input
                      path and resulting_path_bytes for a non-UTF-8 output path.
    -h, --help        Show this help text.
    -V, --version     Print the paladinfs release version.

COMMANDS:
    build-iso <RECIPE.json> <OUTPUT> [--replace] [--json]
                               Use a JSON recipe to copy a TempleOS ISO and import a project folder.
                               --replace allows replacing an existing output after a successful build.
                               An output that is also a project file must be a bootable TempleOS ISO.
    space [--json]             Show volume capacity, bytes marked free and the largest free run.
    verify [--json]            Check live allocations, directory links and native TempleOS boot references.
                               Close any writable mount first. Reported defects cause a nonzero exit.
    create-iso <OUTPUT> [--size-mib N] [--json]
                               Create a new non-bootable data ISO with an empty RedSea volume.
                               --size-mib sets its volume capacity (1–4095 MiB, default 16).
    create-iso <OUTPUT> --boot-from <SOURCE_ISO> [--size-mib N] [--json]
                               Copy a bootable TempleOS distribution ISO. Without a size this
                               produces a byte-for-byte copy. --size-mib sets the total RedSea
                               capacity (1–4095 MiB), which must be at least the source capacity.
    create-iso <OUTPUT> --from-folder <DIRECTORY> [--json]
                               Build a standard ISO 9660 data disc from the contents of a host directory.
                               For all three forms the destination must be a new file. --json reports
                               kind and output_path. Blank RedSea ISOs and explicitly sized bootable
                               ISOs also report volume_offset_bytes and volume_size_bytes.
    compress <INPUT> <OUTPUT> [--skip-bytes N] [--max-bytes N] [--json]
                               Create a TempleOS .Z archive from all or part of a host file.
                               --skip-bytes sets the starting offset. --max-bytes limits the input length.
                               An empty range produces a valid 17-byte archive.
                               In JSON, input_size_bytes counts the bytes compressed and
                               output_size_bytes counts the entire archive, including its header.
    decompress <INPUT> <OUTPUT> [--skip-bytes N] [--max-bytes N] [--json]
                               Expand all or part of a host TempleOS .Z archive.
                               --skip-bytes selects the starting offset in the expanded archive (default 0).
                               --max-bytes limits the bytes saved from there (default through EOF).
                               An empty range creates or replaces the output with an empty file.
                               --json writes input_path, output_path, input_size_bytes,
                               and output_size_bytes to stdout after a successful conversion.
                               For decompression, sizes count the full archive and the bytes saved.
    compress <PATH> [--skip-bytes N] [--max-bytes N] [--json]
                               With --image, replace a live file with a .Z archive of the selected stored bytes.
    decompress <PATH> [--skip-bytes N] [--max-bytes N] [--json]
                               With --image, replace one .Z layer with the selected expanded bytes.
                               Decompression validates archive codes through the end of the selected range.
                               Both commands replace the entire member and discard bytes outside the range.
                               The skip defaults to zero and the limit defaults to the rest of the file.
                               An empty range produces a 17-byte archive or an empty expanded file.
                               Both print the resulting absolute in-image path by default.
                               --json writes original_path, resulting_path, stored_size_before
                               and stored_size_after. Sizes count file bytes including any .Z header.
    volumes [--json]           List the byte offset, size and TempleOS boot status of each volume.
                               --json writes an array with offset, size, boot_status and boot_detail.
    info [--json]              Show the selected volume's boot sector fields and TempleOS boot status.
                               --json includes size_bytes, hexadecimal unique_id, boot_status
                               (bootable, not_bootable or unknown) and a boot_detail explanation.
    stat PATH [--include-deleted] [--deleted-only] [--json]
                               Show metadata for one file or directory (use / for the root).
                               --include-deleted uses the first deleted record in disk order if no live entry matches.
                               --deleted-only selects the first deleted match even if a live entry has the same name.
                               Parent directories must be live.
                               --json writes one object with the same fields as an ls entry.
    find PATTERN [--under PATH] [--min-depth N] [--max-depth N]
                 [--min-size BYTES] [--max-size BYTES] [--has-attr FLAGS] [--lacks-attr FLAGS]
                 [--modified-on DATE] [--modified-between START_DATE END_DATE]
                 [--modified-after TIME] [--modified-before TIME] [--modified-set] [--modified-unset]
                 [--type file|dir] [--include-deleted] [--deleted-only] [--ignore-case] [--json]
                               Match live file and directory names case-sensitively by default.
                               --include-deleted also matches soft-deleted records in live directories.
                               --deleted-only matches only soft-deleted records, even with --include-deleted.
                               Both modes descend only into live directories.
                               --under PATH searches the contents of that directory recursively (default: /).
                               --min-depth N skips matches shallower than N (default: 0).
                               --max-depth N limits descent (default: unlimited).
                               Immediate entries are at depth 1. Equal bounds search exactly that depth.
                               --min-size and --max-size select files by stored byte size.
                               Use either bound or both. Both endpoints are included.
                               --modified-after and --modified-before compare datetime_readable at whole-second precision.
                               Both bounds are exclusive.
                               Use YYYY-MM-DD (midnight) or YYYY-MM-DDTHH:MM:SS in the image's clock time.
                               A quoted timestamp may use a space in place of T.
                               --modified-on YYYY-MM-DD matches the entire recorded day and can be combined with either bound.
                               --modified-between START_DATE END_DATE includes both whole days. Use YYYY-MM-DD for each.
                               These date filters skip entries with unrecorded timestamps.
                               --modified-set matches files and directories with at least one nonzero timestamp byte.
                               --modified-unset matches files and directories whose eight timestamp bytes are all zero.
                               --has-attr requires every listed bit. --lacks-attr requires all listed bits clear.
                               Repeat either option or comma-separate names or 16-bit decimal/0x masks.
                               Names: read-only, hidden, system, vol-id, dir, archive, deleted,
                                      resident, compressed, contiguous, fixed.
                               --type file returns only files. --type dir returns only directories.
                               --ignore-case matches ASCII letters in either case.
                               * matches zero or more bytes. ? matches one byte. Quote wildcard patterns.
                               --json includes each absolute path, path_bytes and ls metadata.
    ls [PATH] [--include-deleted] [--deleted-only] [--json]
                               List immediate entries in a live directory (default: /).
                               --include-deleted also shows soft-deleted entries (X in text, attr bit 0x0100 in JSON).
                               --deleted-only lists only soft-deleted entries, even with --include-deleted.
                               --json includes raw filename bytes, attributes, cluster, size, and datetime bytes.
                               datetime_readable is YYYY-MM-DD HH:MM:SS in the recorded time, or null for all-zero bytes.
    cat <PATH> [--decompress] [--skip-bytes N] [--max-bytes N] [--json]
                               Write stored bytes or expand a .Z archive to stdout.
                               Close any Paladin editor on the source image before using cat or extract.
                               --skip-bytes N skips the first N bytes (default 0).
                               --max-bytes N returns up to N bytes after the skip (default through EOF).
                               Both take nonnegative decimal integers. Skipping past EOF returns zero bytes.
                               --json writes the absolute source_path, byte_count, and contents_base64.
                               With --decompress, both options count expanded bytes.
                               The JSON count and contents describe the bytes returned.
    extract <PATH> <OUTFILE> [--decompress] [--skip-bytes N] [--max-bytes N] [--json]
                               Save stored bytes or expand a .Z archive to a host file.
                               As with cat, skip the first N bytes and optionally limit the remainder.
                               With --decompress, both options count expanded bytes.
                               An empty range creates or replaces the output with an empty file.
                               --json writes the absolute in-image source_path, the supplied host
                               output_path, and bytes_written for the saved range.
    tree [PATH] [--include-deleted] [--deleted-only] [--json]
                               Show the hierarchy below a live directory (default: /).
                               --include-deleted shows soft-deleted entries and descends only into live directories.
                               --deleted-only keeps deleted entries and their live ancestors below the starting directory.
                               --json adds a children array to each directory. Deleted directories have empty arrays.

EXAMPLES:
    paladinfs compress Install.HC span.TXT.Z --skip-bytes 9 --max-bytes 4 --json
    paladinfs decompress Install.HC.Z span.txt --skip-bytes 9 --max-bytes 4 --json
    paladinfs --image disk.img compress /Docs/Notes.TXT --skip-bytes 512 --max-bytes 128 --json
    paladinfs --image disk.img decompress /Apps/Span/Install.HC.Z --skip-bytes 9 --max-bytes 4 --json
    paladinfs --image Tos.iso info --json
    paladinfs --image disk.img find '*.TXT' --deleted-only --type file --ignore-case --json
    paladinfs --image disk.img stat /Notes/Old.TXT --deleted-only --json
    paladinfs --image Tos.iso find '*.hc.z' --under /Kernel --has-attr compressed --lacks-attr hidden --ignore-case --json
    paladinfs --image Tos.iso find '*.HC.Z' --type file --modified-on 2017-06-16 --json
    paladinfs --image Tos.iso find '*.HC.Z' --under /Kernel --modified-between 2017-06-01 2017-06-30 --json
    paladinfs --image disk.img find '*' --modified-unset --type file --json
    paladinfs --image disk.img ls /Kernel --deleted-only --json
    paladinfs --image disk.img tree /Kernel --deleted-only --json
    paladinfs --image Tos.iso extract /StartOS.HC.Z startos.z
    paladinfs --image Tos.iso cat /Apps/Span/Install.HC.Z --decompress --skip-bytes 9 --max-bytes 4 --json
    paladinfs --image Tos.iso extract /Apps/Span/Install.HC.Z span.txt --decompress --skip-bytes 9 --max-bytes 4 --json
    paladinfs --image disk.img --offset 0xB000 ls /
";

fn main() -> ExitCode {
    match dispatch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("paladinfs: {e}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch() -> CliResult {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.first().and_then(|s| s.to_str()) {
        Some("build-iso") => create_iso::build_recipe(&args[1..]),
        Some("create-iso") => create_iso::run(&args[1..]),
        Some(command @ ("compress" | "decompress")) => cmd_host_convert(command, &args[1..]),
        _ => run(&args),
    }
}

#[derive(Serialize)]
struct HostConversionReport<'a> {
    #[serde(serialize_with = "serialize_host_path")]
    input_path: &'a Path,
    #[serde(serialize_with = "serialize_host_path")]
    output_path: &'a Path,
    input_size_bytes: u64,
    output_size_bytes: u64,
}

fn serialize_host_path<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    match path.to_str() {
        Some(text) => serializer.serialize_str(text),
        None => path.as_os_str().serialize(serializer),
    }
}

fn cmd_host_convert(command: &str, args: &[OsString]) -> CliResult {
    let usage = format!(
        "usage: paladinfs {command} INPUT OUTPUT [--skip-bytes N] [--max-bytes N] [--json]"
    );
    let options = FileArgs::parse(command, args, &usage)?;
    let [input, output] = options.paths.as_slice() else {
        return Err(usage.into());
    };
    let input_path = Path::new(input);
    let output_path = Path::new(output);
    let convert = if command == "compress" {
        compression::compress_file_range
    } else {
        compression::decompress_file_range
    };
    let sizes = convert(
        input_path,
        output_path,
        options.range.skip,
        options.range.max,
    )?;
    if options.json {
        let report = HostConversionReport {
            input_path,
            output_path,
            input_size_bytes: sizes.input_size_bytes,
            output_size_bytes: sizes.output_size_bytes,
        };
        write_json_report(&report).map_err(|e| {
            format!("host file conversion succeeded. Could not write the result to stdout: {e}")
        })?;
    } else {
        eprintln!(
            "wrote {} bytes to {}",
            sizes.output_size_bytes,
            output_path.display()
        );
    }
    Ok(())
}

fn write_json_report(report: &impl Serialize) -> std::io::Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, report)?;
    writeln!(stdout)?;
    stdout.flush()
}

/// Parse an integer that may be in decimal or `0x`-prefixed hex.
fn parse_u64(s: &str) -> Result<u64, Box<dyn Error>> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Ok(u64::from_str_radix(hex, 16)?)
    } else {
        Ok(t.parse::<u64>()?)
    }
}

fn parse_attr_mask(option: &str, value: Option<&str>) -> Result<u16, String> {
    let value = value
        .filter(|s| !s.is_empty() && !s.starts_with("--"))
        .ok_or_else(|| format!("{option} requires an attribute name or a 16-bit mask"))?;
    let mut mask = 0;
    for flag in value.split(',').map(str::trim) {
        let bits = match flag.to_ascii_lowercase().as_str() {
            "read-only" | "read_only" => raw::READ_ONLY,
            "hidden" => raw::HIDDEN,
            "system" => raw::SYSTEM,
            "vol-id" | "vol_id" => raw::VOL_ID,
            "dir" => raw::DIR,
            "archive" => raw::ARCHIVE,
            "deleted" => raw::DELETED,
            "resident" => raw::RESIDENT,
            "compressed" => raw::COMPRESSED,
            "contiguous" => raw::CONTIGUOUS,
            "fixed" => raw::FIXED,
            _ => parse_u64(flag).ok().and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| format!("{option}: invalid attribute {flag:?}. Use a flag name or a 16-bit decimal or hex mask (see --help)."))?,
        };
        mask |= bits;
    }
    Ok(mask)
}

enum TypeFilter {
    All,
    File,
    Directory,
}

impl TypeFilter {
    fn includes(&self, entry: &DirEntry) -> bool {
        match self {
            Self::All => true,
            Self::File => !entry.attr.is_dir(),
            Self::Directory => entry.attr.is_dir(),
        }
    }
}

struct ListingOptions<'a> {
    path: Cow<'a, [u8]>,
    visibility: EntryVisibility,
    json: bool,
}

impl<'a> ListingOptions<'a> {
    fn parse(cmd: &str, args: &[&'a str], path_bytes: bool) -> Result<Self, Box<dyn Error>> {
        let usage = match cmd {
            "stat" => "usage: stat PATH [--include-deleted] [--deleted-only] [--json]",
            "ls" => "usage: ls [PATH] [--include-deleted] [--deleted-only] [--json]",
            _ => "usage: tree [PATH] [--include-deleted] [--deleted-only] [--json]",
        };
        let mut path = None;
        let mut include_deleted = false;
        let mut deleted_only = false;
        let mut json = false;
        for &arg in args {
            match arg {
                "--include-deleted" if !include_deleted => include_deleted = true,
                "--deleted-only" if !deleted_only => deleted_only = true,
                "--json" if !json => json = true,
                value
                    if path.is_none()
                        && !matches!(value, "--include-deleted" | "--deleted-only" | "--json") =>
                {
                    path = Some(value);
                }
                _ => return Err(usage.into()),
            }
        }
        let path = match path {
            Some(path) => image_path_arg(path, path_bytes)?,
            None if cmd == "stat" => return Err(usage.into()),
            None => Cow::Borrowed(b"/".as_slice()),
        };
        let visibility = if deleted_only {
            EntryVisibility::DeletedOnly
        } else if include_deleted {
            EntryVisibility::IncludeDeleted
        } else {
            EntryVisibility::LiveOnly
        };
        Ok(Self {
            path,
            visibility,
            json,
        })
    }
}

struct FindOptions<'a> {
    pattern: &'a str,
    under: Option<Cow<'a, [u8]>>,
    min_depth: usize,
    max_depth: Option<usize>,
    file_sizes: Option<RangeInclusive<u64>>,
    modified_on: Option<CDateTime>,
    modified_between: Option<RangeInclusive<i32>>,
    modified_after: Option<CDateTime>,
    modified_before: Option<CDateTime>,
    modified_set: bool,
    modified_unset: bool,
    required_attrs: u16,
    excluded_attrs: u16,
    type_filter: TypeFilter,
    include_deleted: bool,
    ignore_case: bool,
    json: bool,
}

impl<'a> FindOptions<'a> {
    fn parse(args: &[&'a str], path_bytes: bool) -> Result<Self, Box<dyn Error>> {
        const USAGE: &str = "usage: find PATTERN [--under PATH] [--min-depth N] [--max-depth N] \
                             [--min-size BYTES] [--max-size BYTES] [--has-attr FLAGS] [--lacks-attr FLAGS] \
                             [--modified-on DATE] [--modified-between START_DATE END_DATE] [--modified-after TIME] [--modified-before TIME] \
                             [--modified-set] [--modified-unset] \
                             [--type file|dir] [--include-deleted] [--deleted-only] [--ignore-case] [--json] (match a name without /)";
        const FLAGS: &[&str] = &[
            "--under",
            "--min-depth",
            "--max-depth",
            "--min-size",
            "--max-size",
            "--modified-on",
            "--modified-between",
            "--modified-after",
            "--modified-before",
            "--modified-set",
            "--modified-unset",
            "--has-attr",
            "--lacks-attr",
            "--type",
            "--include-deleted",
            "--deleted-only",
            "--ignore-case",
            "--json",
        ];
        fn parse_bound<T: std::str::FromStr>(flag: &str, value: Option<&str>) -> Result<T, String> {
            value
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| format!("{flag} requires a nonnegative integer\n{USAGE}"))
        }
        fn parse_time(flag: &str, value: Option<&str>) -> Result<CDateTime, String> {
            let value = value
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or_else(|| format!("{flag} requires a value\n{USAGE}"))?;
            let parsed = match flag {
                "--modified-on" | "--modified-between" => CDateTime::parse_date(value),
                _ => value.parse(),
            };
            parsed.map_err(|reason| format!("{flag}: {reason}\n{USAGE}"))
        }
        let mut pattern = None;
        let mut under = None;
        let mut min_depth = None;
        let mut max_depth = None;
        let mut min_size = None;
        let mut max_size = None;
        let mut modified_on = None;
        let mut modified_between = None;
        let mut modified_after = None;
        let mut modified_before = None;
        let mut modified_set = false;
        let mut modified_unset = false;
        let mut required_attrs = 0;
        let mut excluded_attrs = 0;
        let mut type_filter = TypeFilter::All;
        let mut include_deleted = false;
        let mut deleted_only = false;
        let mut ignore_case = false;
        let mut json = false;
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            match arg {
                "--under" if under.is_none() => {
                    let path = args.next().filter(|p| !p.is_empty() && !FLAGS.contains(p));
                    let path =
                        path.ok_or_else(|| format!("--under requires a directory path\n{USAGE}"))?;
                    under = Some(image_path_arg(path, path_bytes)?);
                }
                "--min-depth" if min_depth.is_none() => {
                    min_depth = Some(parse_bound(arg, args.next())?);
                }
                "--max-depth" if max_depth.is_none() => {
                    max_depth = Some(parse_bound(arg, args.next())?);
                }
                "--min-size" if min_size.is_none() => {
                    min_size = Some(parse_bound(arg, args.next())?);
                }
                "--max-size" if max_size.is_none() => {
                    max_size = Some(parse_bound(arg, args.next())?);
                }
                "--modified-on" if modified_on.is_none() => {
                    modified_on = Some(parse_time(arg, args.next())?);
                }
                "--modified-between" if modified_between.is_none() => {
                    let start = parse_time(arg, args.next())?.day_number();
                    let end = parse_time(arg, args.next())?.day_number();
                    if start > end {
                        return Err(format!(
                            "{arg}: START_DATE cannot be later than END_DATE\n{USAGE}"
                        )
                        .into());
                    }
                    modified_between = Some(start..=end);
                }
                "--modified-after" if modified_after.is_none() => {
                    modified_after = Some(parse_time(arg, args.next())?);
                }
                "--modified-before" if modified_before.is_none() => {
                    modified_before = Some(parse_time(arg, args.next())?);
                }
                "--modified-set" if !modified_set => modified_set = true,
                "--modified-unset" if !modified_unset => modified_unset = true,
                "--has-attr" => required_attrs |= parse_attr_mask(arg, args.next())?,
                "--lacks-attr" => excluded_attrs |= parse_attr_mask(arg, args.next())?,
                "--type" if matches!(type_filter, TypeFilter::All) => {
                    type_filter = match args.next() {
                        Some("file") => TypeFilter::File,
                        Some("dir") => TypeFilter::Directory,
                        _ => return Err(format!("--type requires file or dir\n{USAGE}").into()),
                    };
                }
                "--include-deleted" if !include_deleted => include_deleted = true,
                "--deleted-only" if !deleted_only => {
                    deleted_only = true;
                    required_attrs |= raw::DELETED;
                }
                "--ignore-case" if !ignore_case => ignore_case = true,
                "--json" if !json => json = true,
                flag if FLAGS.contains(&flag) => return Err(USAGE.into()),
                name if pattern.is_none() && !name.is_empty() && !name.contains('/') => {
                    pattern = Some(name);
                }
                _ => return Err(USAGE.into()),
            }
        }
        if let (Some(after), Some(before)) = (modified_after, modified_before)
            && after > before
        {
            return Err(format!(
                "--modified-after cannot be later than --modified-before\n{USAGE}"
            )
            .into());
        }
        let min_depth = min_depth.unwrap_or(0);
        if max_depth.is_some_and(|max| min_depth > max) {
            return Err(format!("--min-depth cannot exceed --max-depth\n{USAGE}").into());
        }
        let file_sizes = match (min_size, max_size) {
            (None, None) => None,
            (Some(min), Some(max)) if min > max => {
                return Err(format!("--min-size cannot exceed --max-size\n{USAGE}").into());
            }
            (min, max) => Some(min.unwrap_or(0)..=max.unwrap_or(u64::MAX)),
        };
        Ok(Self {
            pattern: pattern.ok_or(USAGE)?,
            under,
            min_depth,
            max_depth,
            file_sizes,
            modified_on,
            modified_between,
            modified_after,
            modified_before,
            modified_set,
            modified_unset,
            required_attrs,
            excluded_attrs,
            type_filter,
            include_deleted: include_deleted || deleted_only,
            ignore_case,
            json,
        })
    }

    fn matches_size(&self, entry: &DirEntry) -> bool {
        self.file_sizes.as_ref().is_none_or(|range| {
            !entry.attr.is_dir()
                && u64::try_from(entry.size).is_ok_and(|size| range.contains(&size))
        })
    }

    fn matches_modified_time(&self, entry: &DirEntry) -> bool {
        let requires_date = self.modified_set
            || self.modified_on.is_some()
            || self.modified_between.is_some()
            || self.modified_after.is_some()
            || self.modified_before.is_some();
        if self.modified_unset {
            return !requires_date && recorded_time(entry).is_none();
        }
        if !requires_date {
            return true;
        }
        recorded_time(entry).is_some_and(|time| {
            self.modified_on.is_none_or(|date| time.same_day(date))
                && self
                    .modified_between
                    .as_ref()
                    .is_none_or(|days| days.contains(&time.day_number()))
                && self.modified_after.is_none_or(|after| time > after)
                && self.modified_before.is_none_or(|before| time < before)
        })
    }
}

fn image_path_arg(path: &str, path_bytes: bool) -> Result<Cow<'_, [u8]>, Box<dyn Error>> {
    if path_bytes {
        let bytes = serde_json::from_str::<Vec<u8>>(path)
            .map_err(|e| format!("--path-bytes requires a JSON array of bytes (0–255): {e}"))?;
        Ok(Cow::Owned(bytes))
    } else {
        Ok(Cow::Borrowed(path.as_bytes()))
    }
}

fn run(args: &[OsString]) -> CliResult {
    // Stop at the subcommand. Each image command interprets its own
    // arguments, including whether an option-like string is a path.
    // Host-only commands are handled separately in dispatch().
    let mut image_path = None;
    let mut offset = None;
    let mut path_bytes = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].to_str() {
            Some("--path-bytes") => {
                if path_bytes {
                    return Err("duplicate --path-bytes".into());
                }
                path_bytes = true;
                i += 1;
            }
            Some("--image") => {
                image_path = Some(Path::new(
                    args.get(i + 1).ok_or("--image requires a value")?,
                ));
                i += 2;
            }
            Some("--offset") => {
                offset = Some(parse_u64(
                    args.get(i + 1)
                        .ok_or("--offset requires a value")?
                        .to_str()
                        .ok_or("invalid Unicode in --offset")?,
                )?);
                i += 2;
            }
            Some("-h" | "--help" | "help") => {
                print!("{HELP_TEXT}");
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("paladinfs {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => break,
        }
    }

    let image_path = image_path.ok_or("--image is required (try --help)")?;
    let (cmd, cmd_args) = args[i..]
        .split_first()
        .ok_or("no subcommand given (try --help)")?;
    let cmd = cmd.to_str().ok_or("invalid Unicode in subcommand")?;
    if path_bytes
        && !matches!(
            cmd,
            "stat" | "ls" | "tree" | "find" | "cat" | "extract" | "compress" | "decompress"
        )
    {
        return Err(format!("{cmd} does not accept an in-image path for --path-bytes").into());
    }
    if matches!(cmd, "cat" | "extract") {
        let options = ReadFileOptions::parse(cmd, cmd_args, path_bytes)?;
        let file = paladin_core::open_image_for_stable_read(image_path)
            .map_err(|e| format!("open {} for {cmd}: {e}", image_path.display()))?;
        let mut img = mount_image(file, offset)?;
        return cmd_read_file(&mut img, options);
    }
    if matches!(cmd, "compress" | "decompress") {
        let usage = format!(
            "usage: paladinfs --image FILE [--offset BYTES] {cmd} PATH [--skip-bytes N] [--max-bytes N] [--json]"
        );
        let options = FileArgs::parse(cmd, cmd_args, &usage)?;
        let [path] = options.paths.as_slice() else {
            return Err(usage.into());
        };
        let path = path
            .to_str()
            .ok_or("invalid Unicode in image command arguments")?;
        let path = image_path_arg(path, path_bytes)?;
        let mode = if cmd == "compress" {
            FileConversion::Compress
        } else {
            FileConversion::Decompress
        };
        let file = paladin_core::open_image_for_edit(image_path)
            .map_err(|e| format!("open {} for editing: {e}", image_path.display()))?;
        let mut img = mount_image(file, offset)?;
        return cmd_convert(&mut img, &path, mode, options.range, options.json);
    }
    let text_args = cmd_args
        .iter()
        .map(|s| {
            s.to_str()
                .ok_or("invalid Unicode in image command arguments")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cmd_args = text_args.as_slice();
    let listing_options = match cmd {
        "ls" | "tree" | "stat" => Some(ListingOptions::parse(cmd, cmd_args, path_bytes)?),
        _ => None,
    };
    let (cmd_args, json) = match (cmd, cmd_args) {
        ("info" | "volumes" | "space" | "verify", ["--json", rest @ ..]) => (rest, true),
        _ => (cmd_args, false),
    };
    let find_options = match cmd {
        "find" => Some(FindOptions::parse(cmd_args, path_bytes)?),
        "info" | "volumes" | "space" | "verify" if !cmd_args.is_empty() => {
            return Err(format!("usage: {cmd} [--json]").into());
        }
        _ => None,
    };
    if cmd == "info" {
        return cmd_info(image_path, offset, json);
    }
    if cmd == "volumes" {
        if offset.is_some() {
            return Err("volumes scans the whole image. Omit --offset.".into());
        }
        return cmd_volumes(image_path, json);
    }
    let file = if cmd == "verify" {
        paladin_core::open_image_for_stable_read(image_path)
            .map_err(|e| format!("open {} for verification: {e}", image_path.display()))?
    } else {
        File::open(image_path).map_err(|e| format!("open {}: {e}", image_path.display()))?
    };
    let mut img = mount_image(file, offset)?;

    if let Some(options) = find_options {
        return cmd_find(&mut img, options);
    }
    if let Some(options) = listing_options {
        return match cmd {
            "stat" => {
                let entry = img.resolve_path_bytes(&options.path, options.visibility, |_, _| {})?;
                cmd_stat(&entry, options.json)
            }
            "tree" => cmd_tree(&mut img, options),
            _ => cmd_ls(&mut img, options),
        };
    }
    match cmd {
        "space" => {
            let space = paladin_core::verify::space_usage(&mut img)?;
            if json {
                write_json_report(&space)?;
            } else {
                println!(
                    "Capacity: {} bytes\nFree: {} bytes\nLargest contiguous free extent: {} bytes",
                    space.capacity_bytes, space.free_bytes, space.largest_free_extent_bytes
                );
            }
            Ok(())
        }
        "verify" => {
            let report = paladin_core::verify::verify_volume(&mut img);
            if json {
                write_json_report(&report)?;
            } else {
                println!("{}", report.summary());
                if let Some(bytes) = report.unreferenced_allocated_bytes
                    && bytes > 0
                {
                    println!(
                        "{bytes} allocated bytes without a live reference (may include soft-deleted content)"
                    );
                }
                for issue in &report.issues {
                    println!(
                        "{}: {}: {}",
                        issue.code,
                        issue.path.as_deref().unwrap_or("(volume)"),
                        issue.message
                    );
                }
            }
            if !report.ok {
                return Err("volume verification found issues".into());
            }
            Ok(())
        }
        other => Err(format!("unknown subcommand: {other} (try --help)").into()),
    }
}

fn mount_image(mut file: File, offset: Option<u64>) -> Result<RedSeaImage<File>, Box<dyn Error>> {
    let offset = match offset {
        Some(offset) => offset,
        None => detect_offset(&mut file)?,
    };
    Ok(RedSeaImage::mount(file, offset).map_err(|e| format!("mount failed: {e}"))?)
}

#[derive(Clone, Copy)]
struct ByteRange {
    skip: u64,
    max: u64,
}

struct FileArgs<'a> {
    paths: Vec<&'a OsString>,
    decompress: bool,
    range: ByteRange,
    json: bool,
}

impl<'a> FileArgs<'a> {
    fn parse(cmd: &str, args: &'a [OsString], usage: &str) -> Result<Self, Box<dyn Error>> {
        let mut paths = Vec::with_capacity(2);
        let mut decompress = false;
        let mut skip_bytes = None;
        let mut max_bytes = None;
        let mut json = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--decompress") if matches!(cmd, "cat" | "extract") => {
                    if decompress {
                        return Err(usage.into());
                    }
                    decompress = true;
                }
                Some("--json") if !json => json = true,
                Some(flag @ ("--skip-bytes" | "--max-bytes")) => {
                    let count = if flag == "--skip-bytes" {
                        &mut skip_bytes
                    } else {
                        &mut max_bytes
                    };
                    if count.is_some() {
                        return Err(usage.into());
                    }
                    let value = args
                        .next()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(|| {
                            format!("{flag} requires a nonnegative decimal byte count\n{usage}")
                        })?;
                    *count = Some(value);
                }
                Some("--json") => return Err(usage.into()),
                _ => paths.push(arg),
            }
        }
        Ok(Self {
            paths,
            decompress,
            range: ByteRange {
                skip: skip_bytes.unwrap_or(0),
                max: max_bytes.unwrap_or(u64::MAX),
            },
            json,
        })
    }
}

struct ReadFileOptions<'a> {
    source: Cow<'a, [u8]>,
    output: Option<&'a Path>,
    decompress: bool,
    range: ByteRange,
    json: bool,
}

impl<'a> ReadFileOptions<'a> {
    fn parse(cmd: &str, args: &'a [OsString], path_bytes: bool) -> Result<Self, Box<dyn Error>> {
        // In the original cat PATH [--decompress] syntax the first argument
        // could itself name a member called "--decompress".
        if !path_bytes
            && cmd == "cat"
            && matches!(args.len(), 1 | 2)
            && args.iter().all(|arg| arg == "--decompress")
        {
            return Ok(Self {
                source: Cow::Borrowed(b"--decompress"),
                output: None,
                decompress: args.len() == 2,
                range: ByteRange {
                    skip: 0,
                    max: u64::MAX,
                },
                json: false,
            });
        }
        let usage = if cmd == "cat" {
            "usage: cat PATH [--decompress] [--skip-bytes N] [--max-bytes N] [--json]"
        } else {
            "usage: extract PATH OUTFILE [--decompress] [--skip-bytes N] [--max-bytes N] [--json]"
        };
        let options = FileArgs::parse(cmd, args, usage)?;
        let (source, output) = match (cmd, options.paths.as_slice()) {
            ("cat", [source]) => (*source, None),
            ("extract", [source, output]) => (*source, Some(Path::new(*output))),
            _ => return Err(usage.into()),
        };
        Ok(Self {
            source: image_path_arg(
                source
                    .to_str()
                    .ok_or_else(|| format!("invalid Unicode in {cmd} source path"))?,
                path_bytes,
            )?,
            output,
            decompress: options.decompress,
            range: options.range,
            json: options.json,
        })
    }
}

#[derive(Serialize)]
struct ExtractReport<'a> {
    source_path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_path_bytes: Option<&'a [u8]>,
    #[serde(serialize_with = "serialize_host_path")]
    output_path: &'a Path,
    bytes_written: u64,
}

fn cmd_read_file(img: &mut RedSeaImage<File>, options: ReadFileOptions<'_>) -> CliResult {
    let mut source_path = Vec::new();
    let entry =
        img.resolve_path_bytes(&options.source, EntryVisibility::LiveOnly, |_, entry| {
            if options.json {
                source_path.push(b'/');
                source_path.extend_from_slice(&entry.name);
            }
        })?;
    let range = options.range;
    let Some(output_path) = options.output else {
        if entry.attr.is_dir() {
            return Err(paladin_core::RedSeaError::PathNotFound {
                path: String::from_utf8_lossy(&options.source).into_owned(),
            }
            .into());
        }
        let (bytes, expanded_range) = if options.decompress {
            (img.read_file(&entry)?, Some(range))
        } else {
            (img.read_file_range(&entry, range.skip, range.max)?, None)
        };
        let json_path = options.json.then_some(source_path.as_slice());
        return cat_to_stdout(&bytes, expanded_range, json_path);
    };
    let bytes_written = img.export_file_range(
        &entry,
        output_path,
        options.decompress,
        range.skip,
        range.max,
    )?;
    if options.json {
        let report = ExtractReport {
            source_path: String::from_utf8_lossy(&source_path),
            source_path_bytes: non_utf8_bytes(&source_path),
            output_path,
            bytes_written,
        };
        write_json_report(&report).map_err(|e| {
            format!("extraction succeeded. Could not write the result to stdout: {e}")
        })?;
    } else {
        eprintln!("wrote {bytes_written} bytes to {}", output_path.display());
    }
    Ok(())
}

fn write_cat_contents(
    bytes: &[u8],
    expanded_range: Option<ByteRange>,
    out: &mut impl Write,
) -> paladin_core::Result<u64> {
    if let Some(range) = expanded_range {
        return compression::decompress_range_to(bytes, range.skip, range.max, out);
    }
    out.write_all(bytes)?;
    Ok(bytes.len() as u64)
}

fn non_utf8_bytes(path: &[u8]) -> Option<&[u8]> {
    std::str::from_utf8(path).is_err().then_some(path)
}

fn cat_to_stdout(
    bytes: &[u8],
    expanded_range: Option<ByteRange>,
    json_path: Option<&[u8]>,
) -> CliResult {
    let mut stdout = std::io::stdout().lock();
    if let Some(path) = json_path {
        // Validate the requested contents before starting the JSON document.
        let byte_count = write_cat_contents(bytes, expanded_range, &mut std::io::sink())?;
        stdout.write_all(b"{\"source_path\":")?;
        serde_json::to_writer(&mut stdout, &String::from_utf8_lossy(path))?;
        if let Some(bytes) = non_utf8_bytes(path) {
            stdout.write_all(b",\"source_path_bytes\":")?;
            serde_json::to_writer(&mut stdout, bytes)?;
        }
        write!(
            stdout,
            ",\"byte_count\":{byte_count},\"contents_base64\":\""
        )?;
        {
            let mut encoder = EncoderWriter::new(&mut stdout, &STANDARD);
            write_cat_contents(bytes, expanded_range, &mut encoder)?;
            encoder.finish()?;
        }
        writeln!(stdout, "\"}}")?;
    } else {
        write_cat_contents(bytes, expanded_range, &mut stdout)?;
    }
    stdout.flush()?;
    Ok(())
}

#[derive(Serialize)]
struct ConversionReport<'a> {
    original_path: Cow<'a, str>,
    resulting_path: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_path_bytes: Option<&'a [u8]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resulting_path_bytes: Option<&'a [u8]>,
    stored_size_before: i64,
    stored_size_after: i64,
}

fn cmd_convert(
    img: &mut RedSeaImage<File>,
    path: &[u8],
    mode: FileConversion,
    range: ByteRange,
    json: bool,
) -> CliResult {
    let mut original_path = Vec::new();
    let mut parent = None;
    let entry = img.resolve_path_bytes(path, EntryVisibility::LiveOnly, |clus, entry| {
        parent = Some(clus);
        original_path.push(b'/');
        original_path.extend_from_slice(&entry.name);
    })?;
    let parent = parent.ok_or("conversion requires a path to a live file")?;
    let converted = img
        .convert_file_range_in(parent, &entry.name, mode, range.skip, range.max)
        .map_err(|e| format!("{}: {e}", String::from_utf8_lossy(path)))?;
    let mut resulting_path = original_path[..original_path.len() - entry.name.len()].to_vec();
    resulting_path.extend_from_slice(&converted.name);
    let write_result = if json {
        let report = ConversionReport {
            original_path: String::from_utf8_lossy(&original_path),
            resulting_path: String::from_utf8_lossy(&resulting_path),
            original_path_bytes: non_utf8_bytes(&original_path),
            resulting_path_bytes: non_utf8_bytes(&resulting_path),
            stored_size_before: converted.stored_size_before,
            stored_size_after: converted.stored_size_after,
        };
        write_json_report(&report)
    } else {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", String::from_utf8_lossy(&resulting_path))
            .and_then(|()| stdout.flush())
    };
    write_result.map_err(|e| {
        format!("image conversion succeeded. Could not write the result to stdout: {e}")
    })?;
    Ok(())
}

// Keep the scan and boot checks on the same handle. Ordinary readers can
// still report geometry during an edit, but cannot verify boot references.
fn open_for_boot_check(path: &Path) -> Result<(File, Option<String>), Box<dyn Error>> {
    match paladin_core::open_image_for_stable_read(path) {
        Ok(file) => Ok((file, None)),
        Err(error) => {
            let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
            Ok((file, Some(error.to_string())))
        }
    }
}

#[derive(Serialize)]
struct BootReport {
    boot_status: &'static str,
    boot_detail: String,
    #[serde(skip)]
    label: &'static str,
}

fn boot_report(
    lock_error: Option<&str>,
    inspect: impl FnOnce() -> paladin_core::Result<BootStatus>,
) -> BootReport {
    let inspection = match lock_error {
        Some(error) => Err(error.to_owned()),
        None => inspect().map_err(|error| error.to_string()),
    };
    let (boot_status, label) = match &inspection {
        Ok(BootStatus::BootableIso | BootStatus::BootablePartition) => ("bootable", "Bootable"),
        Ok(BootStatus::NoLoader | BootStatus::Invalid(_)) => ("not_bootable", "Not bootable"),
        Ok(BootStatus::Unrecognized) | Err(_) => ("unknown", "Unknown"),
    };
    BootReport {
        boot_status,
        boot_detail: inspection.map_or_else(|error| error, |status| status.detail().to_owned()),
        label,
    }
}

#[derive(Serialize)]
struct VolumeRow {
    offset: u64,
    size: i128,
    #[serde(flatten)]
    boot: BootReport,
}

fn cmd_volumes(path: &Path, json: bool) -> CliResult {
    let (mut file, lock_error) = open_for_boot_check(path)?;
    let volumes = detect_volumes(&mut file).map_err(|e| format!("volume scan failed: {e}"))?;
    let rows = volumes.into_iter().map(|volume| {
        let offset = volume.byte_offset;
        let boot = boot_report(lock_error.as_deref(), || {
            let mut image = RedSeaImage::mount(&mut file, offset)?;
            boot_status(&mut image)
        });
        VolumeRow {
            offset,
            size: i128::from(volume.boot.sects) * SECTOR_SIZE as i128,
            boot,
        }
    });
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::Serializer::new(&mut out).collect_seq(rows)?;
        writeln!(out)?;
    } else {
        writeln!(
            out,
            "{:<18}  {:<20}  BOOT STATUS",
            "OFFSET (bytes)", "SIZE (bytes)"
        )?;
        for row in rows {
            writeln!(
                out,
                "{:<#18X}  {:<20}  {}",
                row.offset, row.size, row.boot.label
            )?;
        }
    }
    Ok(())
}

fn detect_offset(file: &mut File) -> Result<u64, Box<dyn Error>> {
    let volumes = detect_volumes(file).map_err(|e| format!("volume scan failed: {e}"))?;
    match volumes.as_slice() {
        [only] => Ok(only.byte_offset),
        [] => Err("no RedSea volume found on a 512-byte boundary. \
                   If you know its byte offset, use --offset <BYTES>."
            .into()),
        several => {
            let mut message =
                String::from("multiple RedSea volumes found. Rerun with one of these byte offsets");
            for volume in several {
                write!(
                    message,
                    "\n  --offset 0x{:X}  ({} sectors)",
                    volume.byte_offset, volume.boot.sects
                )?;
            }
            Err(message.into())
        }
    }
}

#[derive(Serialize)]
struct VolumeInfo {
    drv_offset: i64,
    sects: i64,
    size_bytes: i128,
    root_clus: i64,
    bitmap_sects: i64,
    data_area: i64,
    volume_end: i64,
    unique_id: String,
    #[serde(flatten)]
    boot: BootReport,
}

fn cmd_info(path: &Path, offset: Option<u64>, json: bool) -> CliResult {
    let (file, lock_error) = open_for_boot_check(path)?;
    let mut image = mount_image(file, offset)?;
    let report = boot_report(lock_error.as_deref(), || boot_status(&mut image));
    let boot = image.boot();
    let BootSector {
        drv_offset,
        sects,
        root_clus,
        bitmap_sects,
        unique_id,
    } = *boot;
    let data_area = boot.data_area();
    let volume_end = boot.volume_end();
    let size_bytes = i128::from(sects) * SECTOR_SIZE as i128;
    let unique_id = u64::from_ne_bytes(unique_id.to_ne_bytes());
    if json {
        write_json_report(&VolumeInfo {
            drv_offset,
            sects,
            size_bytes,
            root_clus,
            bitmap_sects,
            data_area,
            volume_end,
            unique_id: format!("{unique_id:#018x}"),
            boot: report,
        })?;
    } else {
        let mut out = std::io::stdout().lock();
        writeln!(out, "drv_offset    = {drv_offset}")?;
        match i64::try_from(size_bytes) {
            Ok(bytes) => writeln!(out, "sects         = {sects}  ({bytes} bytes)")?,
            Err(_) => writeln!(out, "sects         = {sects}  (byte-size overflow)")?,
        }
        writeln!(out, "root_clus     = {root_clus}")?;
        writeln!(out, "bitmap_sects  = {bitmap_sects}")?;
        writeln!(out, "data_area     = {data_area}")?;
        writeln!(out, "volume_end    = {volume_end}")?;
        writeln!(out, "unique_id     = {unique_id:#018x}")?;
        writeln!(out, "boot_status   = {}", report.label)?;
        writeln!(out, "boot_detail   = {}", report.boot_detail)?;
    }
    Ok(())
}

/// Resolve a volume directory and visit the on-disk entries along its path.
fn resolve_dir<R: std::io::Read + std::io::Seek>(
    img: &mut RedSeaImage<R>,
    path: &[u8],
    visit: impl FnMut(i64, &DirEntry),
) -> Result<DirEntry, Box<dyn Error>> {
    img.resolve_directory_bytes(path, visit).map_err(|e| {
        format!(
            "cannot resolve directory {}: {e}",
            String::from_utf8_lossy(path)
        )
        .into()
    })
}

fn recorded_time(entry: &DirEntry) -> Option<CDateTime> {
    (entry.datetime != [0; 8]).then(|| CDateTime::from_bytes(&entry.datetime))
}

#[derive(Serialize)]
struct ListingEntry<'a> {
    name: Cow<'a, str>,
    name_bytes: &'a [u8],
    kind: &'static str,
    attr: u16,
    clus: i64,
    size: i64,
    datetime: [u8; 8],
    datetime_readable: Option<String>,
}

impl<'a> From<&'a DirEntry> for ListingEntry<'a> {
    fn from(e: &'a DirEntry) -> Self {
        Self {
            name: e.name_str(),
            name_bytes: &e.name,
            kind: if e.attr.is_dir() { "directory" } else { "file" },
            attr: e.attr.raw(),
            clus: e.clus,
            size: e.size,
            datetime: e.datetime,
            datetime_readable: recorded_time(e).map(|time| time.to_string()),
        }
    }
}

fn cmd_stat(entry: &DirEntry, json: bool) -> CliResult {
    let metadata = ListingEntry::from(entry);
    let mut out = std::io::stdout().lock();
    if json {
        serde_json::to_writer(&mut out, &metadata)?;
        writeln!(out)?;
    } else {
        writeln!(out, "name       = {:?}", metadata.name)?;
        writeln!(out, "name_bytes = {:02x?}", metadata.name_bytes)?;
        writeln!(out, "kind       = {}", metadata.kind)?;
        writeln!(out, "attr       = {:#06x} ({})", metadata.attr, entry.attr)?;
        writeln!(out, "clus       = {}", metadata.clus)?;
        writeln!(out, "size       = {} bytes", metadata.size)?;
        writeln!(out, "datetime   = {:02x?}", metadata.datetime)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct FindMatch<'a> {
    path: Cow<'a, str>,
    path_bytes: &'a [u8],
    #[serde(flatten)]
    metadata: ListingEntry<'a>,
}

fn cmd_find<R: std::io::Read + std::io::Seek>(
    img: &mut RedSeaImage<R>,
    options: FindOptions<'_>,
) -> CliResult {
    let mut walk = WalkOptions {
        max_depth: options.max_depth,
        visibility: if options.include_deleted {
            EntryVisibility::IncludeDeleted
        } else {
            EntryVisibility::LiveOnly
        },
        ..WalkOptions::default()
    };
    let root = match options.under.as_deref() {
        Some(path) if path.iter().any(|&b| b != b'/') => {
            resolve_dir(img, path, |parent, entry| {
                walk.ancestors.insert(parent);
                walk.path_prefix.push(b'/');
                walk.path_prefix.extend_from_slice(&entry.name);
            })?
            .clus
        }
        _ => img.boot().root_clus,
    };
    // Delay output until the walk succeeds so a read error cannot be mistaken
    // for a complete search. Retain only matching entries and their paths.
    let mut matches = Vec::new();
    walk_directory(img, root, walk, |event| {
        if let WalkEvent::Entry {
            entry, path, depth, ..
        } = event
            && depth >= options.min_depth
            && entry.attr.has_all(options.required_attrs)
            && !entry.attr.has_any(options.excluded_attrs)
            && options.type_filter.includes(&entry)
            && options.matches_size(&entry)
            && options.matches_modified_time(&entry)
            && matches_name(options.pattern.as_bytes(), &entry.name, options.ignore_case)
        {
            matches.push((path.to_vec(), entry));
        }
        Ok(())
    })?;

    let mut out = std::io::stdout().lock();
    if options.json {
        let rows = matches.iter().map(|(path, entry)| FindMatch {
            path: String::from_utf8_lossy(path),
            path_bytes: path,
            metadata: ListingEntry::from(entry),
        });
        serde_json::Serializer::new(&mut out).collect_seq(rows)?;
        writeln!(out)?;
    } else {
        for (path, _) in matches {
            writeln!(out, "{}", String::from_utf8_lossy(&path))?;
        }
    }
    Ok(())
}

fn cmd_ls<R: std::io::Read + std::io::Seek>(
    img: &mut RedSeaImage<R>,
    options: ListingOptions<'_>,
) -> CliResult {
    let clus = resolve_dir(img, &options.path, |_, _| {})?.clus;
    let entries = read_children(img, clus, options.visibility)?;
    let mut out = std::io::stdout().lock();
    if options.json {
        let rows = entries.iter().map(ListingEntry::from);
        serde_json::Serializer::new(&mut out).collect_seq(rows)?;
        writeln!(out)?;
    } else {
        for e in entries {
            let kind = if e.attr.is_dir() { "d" } else { "-" };
            writeln!(out, "{} {} {:>10} {}", kind, e.attr, e.size, e.name_str())?;
        }
    }
    Ok(())
}

fn cmd_tree<R: std::io::Read + std::io::Seek>(
    img: &mut RedSeaImage<R>,
    options: ListingOptions<'_>,
) -> CliResult {
    let ListingOptions {
        path,
        visibility,
        json,
    } = options;
    // A scoped tree cannot descend back into a parent of its starting directory.
    // Deleted-only output still traverses live directories to find their tombstones.
    let deleted_only = visibility == EntryVisibility::DeletedOnly;
    let mut walk = WalkOptions {
        visibility: if deleted_only {
            EntryVisibility::IncludeDeleted
        } else {
            visibility
        },
        ..WalkOptions::default()
    };
    let root = resolve_dir(img, &path, |parent, _| {
        walk.ancestors.insert(parent);
    })?;
    let mut out = std::io::stdout().lock();
    // Publish JSON only after every directory read succeeds.
    let mut document = Vec::new();
    if json {
        append_tree_entry(&mut document, &root, false)?;
    } else {
        let heading = if path.is_empty() { b"/" } else { path.as_ref() };
        writeln!(out, "{}", String::from_utf8_lossy(heading))?;
    }

    let mut pending_ancestors = Vec::new();
    walk_directory(img, root.clus, walk, |event| {
        match event {
            WalkEvent::Entry {
                entry,
                depth,
                repeated,
                ..
            } if deleted_only && !entry.attr.is_deleted() => {
                // Defer each live ancestor until its first deleted descendant.
                if entry.attr.is_dir() && !repeated {
                    pending_ancestors.push((entry, depth));
                }
            }
            WalkEvent::Entry {
                entry,
                depth,
                repeated,
                ..
            } => {
                let ancestors = pending_ancestors
                    .drain(..)
                    .map(|(dir, level)| (dir, level, false));
                for (node, level, cycle) in ancestors.chain([(entry, depth, repeated)]) {
                    if json {
                        append_tree_entry(&mut document, &node, cycle)?;
                    } else {
                        let indent = "  ".repeat(level);
                        let marker = if node.attr.is_dir() { "/" } else { "" };
                        let deleted = if node.attr.is_deleted() {
                            " [deleted]"
                        } else {
                            ""
                        };
                        writeln!(out, "{indent}{}{marker}{deleted}", node.name_str())?;
                    }
                }
            }
            WalkEvent::EndDirectory => {
                // An ancestor still pending here contained no matches.
                if pending_ancestors.pop().is_none() && json {
                    document.extend_from_slice(b"]}");
                }
            }
        }
        Ok(())
    })?;
    if json {
        document.push(b'\n');
        out.write_all(&document)?;
    }
    Ok(())
}

fn walk_directory<R: std::io::Read + std::io::Seek>(
    img: &mut RedSeaImage<R>,
    root: i64,
    options: WalkOptions,
    mut visit: impl FnMut(WalkEvent<'_>) -> CliResult,
) -> CliResult {
    paladin_core::walk::walk_directory(img, root, options, |event| {
        if let WalkEvent::Entry {
            entry,
            depth,
            repeated: true,
            ..
        } = &event
        {
            let lead = "  ".repeat(depth + 1);
            eprintln!(
                "{lead}[cycle detected: cluster {} already visited; skipping]",
                entry.clus
            );
        }
        visit(event)
    })
}

fn append_tree_entry(document: &mut Vec<u8>, entry: &DirEntry, repeated: bool) -> CliResult {
    // A completed sibling ends in '}'. An open children array ends in '['.
    if document.last() == Some(&b'}') {
        document.push(b',');
    }
    serde_json::to_writer(&mut *document, &ListingEntry::from(entry))?;
    if entry.attr.is_dir() {
        // Reopen the serialized metadata object so children can be written by
        // the iterative walk, even for trees deeper than the call stack.
        let closing_brace = document.pop();
        debug_assert_eq!(closing_brace, Some(b'}'));
        if repeated {
            document.extend_from_slice(br#","children":[],"cycle":true}"#);
        } else if entry.attr.is_deleted() {
            document.extend_from_slice(br#","children":[]}"#);
        } else {
            document.extend_from_slice(br#","children":["#);
        }
    }
    Ok(())
}
