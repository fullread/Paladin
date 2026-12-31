"""Build Paladin's Windows binaries with portable source locations, or check a release."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ("paladin", "paladinfs")
# Require a directory between the separators to avoid matching URLs.
WINDOWS_PATH = re.compile(r"[A-Za-z]:[\\/][^\\/:*?\"<>|\x00-\x1f]+[\\/]")


def build():
    host = subprocess.check_output(
        ["rustc", "--print", "host-tuple"], cwd=ROOT, text=True
    ).strip()
    if "-windows-" not in host:
        raise ValueError("Run the Windows release build on Windows.")
    # Map only sources Cargo selected. Other registry caches can change between
    # builds, for example when cargo package verifies a temporary registry.
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", host],
            cwd=ROOT,
        )
    )
    target = Path(metadata["target_directory"])
    build_dir = Path(metadata.get("build_directory", target))
    paths = {
        ROOT: "paladin",
        target: "build",
        build_dir: "build",
        build_dir / "release" / "build": "generated",
    }
    for package in metadata["packages"]:
        if (package["source"] or "").startswith("registry+"):
            paths[Path(package["manifest_path"]).parent.parent] = "crates"

    # rustc uses the last matching prefix. Encoded flags preserve spaces in paths.
    env = os.environ.copy()
    flags = env.get("CARGO_ENCODED_RUSTFLAGS")
    if flags is None:
        flags = "\x1f".join(env.get("RUSTFLAGS", "").split())
    remaps = [
        f"--remap-path-prefix={path}={paths[path]}"
        for path in sorted(paths, key=lambda p: len(p.parts))
    ]
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(filter(None, [flags, *remaps]))
    # Read Cargo's artifact paths so custom target directories also work.
    command = ["cargo", "build", "--locked", "--release", "--workspace", "--bins"]
    messages = subprocess.check_output(
        [*command, "--message-format=json-render-diagnostics"], cwd=ROOT, env=env
    )
    artifacts = {}
    for line in messages.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message["executable"]:
            artifacts[message["target"]["name"]] = Path(message["executable"])
    return [artifacts[name] for name in PROGRAMS]


def check(path):
    data = path.read_bytes()
    if not data.startswith(b"MZ"):
        raise ValueError(f"{path.name} is not a Windows executable")
    if WINDOWS_PATH.search(data.decode("utf-8", errors="replace")):
        raise ValueError(f"{path.name} contains an absolute Windows path")
    # A wide string may start at either byte alignment.
    for offset in (0, 1):
        if WINDOWS_PATH.search(data[offset:].decode("utf-16le", errors="replace")):
            raise ValueError(f"{path.name} contains a wide Windows path")
    print(f"{path.name} passed the build path check")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", type=Path, metavar="DIRECTORY",
        help="check both executables in DIRECTORY without rebuilding",
    )
    args = parser.parse_args()
    if args.check:
        binaries = [args.check / (name + ".exe") for name in PROGRAMS]
    else:
        try:
            binaries = build()
        except subprocess.CalledProcessError as error:
            return error.returncode
        except (OSError, ValueError) as error:
            parser.error(str(error))
    failed = False
    for path in binaries:
        try:
            check(path)
        except (OSError, ValueError) as error:
            print(error, file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
