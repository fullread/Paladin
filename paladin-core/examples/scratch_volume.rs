//! Create a blank RedSea image for hands-on testing.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use paladin_core::RedSeaFormatter;

const USAGE: &str = "usage: scratch_volume [--replace] <path> [sectors] (default 1024 × 512 bytes)";

struct Options {
    path: PathBuf,
    sectors: i64,
    replace: bool,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut positional = Vec::new();
        let mut replace = false;
        let mut flags = true;
        for arg in args {
            if flags && arg == "--" {
                flags = false;
            } else if flags && arg == "--replace" {
                if replace {
                    return Err("--replace given twice".into());
                }
                replace = true;
            } else if flags && arg.to_string_lossy().starts_with("--") {
                return Err(format!("unknown option {}", arg.to_string_lossy()));
            } else {
                positional.push(arg);
            }
        }
        let (path, sectors) = match positional.as_slice() {
            [path] => (path, 1024),
            [path, count] => (
                path,
                count
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("invalid sector count {}", count.to_string_lossy()))?,
            ),
            _ => return Err(USAGE.into()),
        };
        Ok(Self {
            path: PathBuf::from(path),
            sectors,
            replace,
        })
    }

    fn create(&self) -> paladin_core::Result<()> {
        RedSeaFormatter::create_image_file(&self.path, self.sectors, self.replace)
    }
}

fn main() -> ExitCode {
    let options = match Options::parse(env::args_os().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    match options.create() {
        Ok(()) => {
            println!(
                "wrote {} ({} RedSea sectors)",
                options.path.display(),
                options.sectors
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{}: {error}", options.path.display());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paladin_core::RedSeaImage;
    use std::fs::{self, File};

    #[test]
    fn invalid_counts_and_implicit_replacement_preserve_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original.img");
        fs::write(&path, b"keep me").unwrap();
        for count in [
            "oops",
            "-1",
            "0",
            "1",
            "2",
            "36028797018963968",
            "9223372036854775808",
        ] {
            let args = [
                path.clone().into_os_string(),
                count.into(),
                "--replace".into(),
            ];
            if let Ok(options) = Options::parse(args) {
                assert!(options.create().is_err(), "accepted {count}");
            }
            assert_eq!(fs::read(&path).unwrap(), b"keep me");
        }
        let options = Options::parse([path.into_os_string()]).unwrap();
        assert!(options.create().is_err());
        assert_eq!(fs::read(&options.path).unwrap(), b"keep me");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn creates_default_image_and_replaces_only_an_unlocked_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scratch.img").into_os_string();
        Options::parse([path.clone()]).unwrap().create().unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(original.len(), 1024 * 512);
        let options = Options::parse(["--replace".into(), path.clone(), "3".into()]).unwrap();
        let locked = File::options().read(true).write(true).open(&path).unwrap();
        locked.try_lock().unwrap();
        assert!(options.create().is_err());
        drop(locked);
        assert!(original == fs::read(&path).unwrap());
        options.create().unwrap();
        let disk = File::open(&path).unwrap();
        assert_eq!(disk.metadata().unwrap().len(), 3 * 512);
        assert_eq!(RedSeaImage::mount(disk, 0).unwrap().boot().sects, 3);
    }
}
