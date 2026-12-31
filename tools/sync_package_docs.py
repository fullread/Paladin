"""Prepare the specification and license for the standalone Cargo packages."""

import json
from pathlib import Path
import re
import subprocess


def package_spec(spec, package):
    # A standalone crate has neither the workspace root nor its sibling crate.
    # Qualify relative file links, keeping fragment-only and external links intact.
    prefix = f"{package['repository']}/blob/v{package['version']}/".encode("utf-8")
    return re.sub(rb"\]\((?![#/]|[\w+.-]+:)", b"](" + prefix, spec)


def main():
    root = Path(__file__).resolve().parents[1]
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--no-deps", "--locked", "--offline"],
        cwd=root,
    ))
    packages = {p["name"]: p for p in metadata["packages"]}
    spec = (root / "REDSEA-SPEC.md").read_bytes()
    license_text = (root / "LICENSE").read_bytes()
    for crate in ("paladin-core", "paladin-gui"):
        for name, data in (
            ("REDSEA-SPEC.md", package_spec(spec, packages[crate])),
            ("LICENSE", license_text),
        ):
            destination = root / crate / name
            if not destination.exists() or destination.read_bytes() != data:
                destination.write_bytes(data)
                print(f"Updated {crate}/{name}")


if __name__ == "__main__":
    main()
