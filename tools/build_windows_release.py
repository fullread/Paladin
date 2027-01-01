"""Build Paladin's Windows binaries with portable source locations, or check a release."""

import re
import sys

if __package__:
    from . import _release
else:
    import _release


# Require a directory between the separators to avoid matching URLs.
WINDOWS_PATH = re.compile(r"[A-Za-z]:[\\/][^\\/:*?\"<>|\x00-\x1f]+[\\/]")


def check(path, _prefixes=()):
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
    return _release.main(__doc__, "Windows", check, ".exe")


if __name__ == "__main__":
    sys.exit(main())
