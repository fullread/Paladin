"""Build Paladin's Linux binaries with portable source locations, or check a release."""

import os
import sys

if __package__:
    from . import _release
else:
    import _release


# Also catch paths from other machines when checking an extracted release.
# Linux binaries legitimately refer to /usr, /lib, /tmp/.X11-unix and rustc's
# portable /rustc/<hash> and /cargo/registry/<hash> source locations.
BUILD_PATHS = (
    b"/home/", b"/root/", b"/.cargo/", b"/.rustup/", b"/registry/src/",
    b"/git/checkouts/", b"/target/release/", b"/release/build/",
)


def check(path, prefixes=(_release.ROOT,)):
    data = path.read_bytes()
    if not data.startswith(b"\x7fELF"):
        raise ValueError(f"{path.name} is not an ELF executable")
    local_paths = tuple(os.fsencode(prefix) + b"/" for prefix in prefixes)
    if any(prefix in data for prefix in BUILD_PATHS + local_paths):
        raise ValueError(f"{path.name} contains a local build path")
    print(f"{path.name} passed the build path check")


def main():
    return _release.main(__doc__, "Linux", check)


if __name__ == "__main__":
    sys.exit(main())
