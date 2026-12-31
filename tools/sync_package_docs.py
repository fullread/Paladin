"""Copy the workspace specification and license into the Cargo source packages."""

from pathlib import Path


def main():
    root = Path(__file__).resolve().parents[1]
    for name in ("REDSEA-SPEC.md", "LICENSE"):
        canonical = (root / name).read_bytes()
        for crate in ("paladin-core", "paladin-gui"):
            destination = root / crate / name
            if not destination.exists() or destination.read_bytes() != canonical:
                destination.write_bytes(canonical)
                print(f"Updated {crate}/{name}")


if __name__ == "__main__":
    main()
