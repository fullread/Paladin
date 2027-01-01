# Contributing to Paladin

Bug reports, documentation fixes, tests and code changes are welcome.
Start by [checking existing issues](https://github.com/fullread/Paladin/issues)
for the same behavior or idea.

## Report a problem or suggest a feature

- [Report a bug](https://github.com/fullread/Paladin/issues/new?template=bug_report.yml)
  with your Paladin and operating system versions, the steps you took and what happened.
  For Linux GUI issues, include the desktop environment and whether you used X11 or Wayland.
  For an image problem, include the image type and whether you opened it
  read-only or writable.
- [Request a feature](https://github.com/fullread/Paladin/issues/new?template=feature_request.yml)
  by describing the task and how you would like to complete it.

Issues are public. Keep private images off GitHub and remove personal paths,
filenames and file contents from screenshots and logs. A short recipe for
reproducing a problem on a blank image is especially helpful.

## Build and test

Paladin 1.1.0 targets Windows x64 and Debian 13 amd64 with X11 or Wayland.
Install stable Rust and the [Windows build tools](README.md#building-and-testing)
or follow the [Debian setup](README.md#debian-13-source-build). Run these
commands from the repository root as a regular user so permission tests
can exercise read-only files.

```sh
cargo build --locked --workspace
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --doc
cargo update-archive-links --check
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

The standard checks work without a TempleOS ISO. For a disposable RedSea
volume, choose a new filename and run
`cargo run --locked -p paladin-core --example scratch_volume -- scratch.img`.
Start the GUI with `cargo run --locked -p paladin-gui` and choose
**File → Open ISO...** to open `scratch.img`. Use a copy when testing edits
to an existing image.

## Cross-platform features

Keep CLI commands, JSON fields and GUI actions consistent on Windows and
Linux. Share the implementation and regression tests where possible. If a
desktop lacks an input method, provide a menu or keyboard action for the
same task. For example, **File → Import files…** works even when a Wayland
file manager cannot drop files into Paladin.

## Open a pull request

Keep each change focused. Explain the problem, how the change addresses it
and which checks you ran. For a bug fix, include a regression test when
possible. A screenshot helps reviewers check visible GUI changes.

If you edit the [RedSea specification](REDSEA-SPEC.md), update the root file
and refresh the package copies. Run `python tools/sync_package_docs.py` on
Windows or `python3 tools/sync_package_docs.py` on Debian.
Include those changes in the same pull request. Keep disk images, extracted
TempleOS files and build outputs out of the commit.
