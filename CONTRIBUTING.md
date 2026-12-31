# Contributing to Paladin

Bug reports, documentation fixes, tests and code changes are welcome.
Start by [checking existing issues](https://github.com/fullread/Paladin/issues)
for the same behavior or idea.

## Report a problem or suggest a feature

- [Report a bug](https://github.com/fullread/Paladin/issues/new?template=bug_report.yml)
  with your Paladin and Windows versions, the steps you took and what happened.
  For an image problem, include the image type and whether you opened it
  read-only or writable.
- [Request a feature](https://github.com/fullread/Paladin/issues/new?template=feature_request.yml)
  by describing the task and how you would like to complete it.

Issues are public. Keep private images off GitHub and remove personal paths,
filenames and file contents from screenshots and logs. A short recipe for
reproducing a problem on a blank image is especially helpful.

## Build and test on Windows

Paladin 1.0 targets Windows x64. Install stable Rust and the
[Windows build tools](README.md#building-and-testing). From the repository
root, run these commands in PowerShell.

```powershell
cargo build --locked --workspace
cargo test --locked --workspace --all-targets
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

The standard checks work without a TempleOS ISO. For a disposable RedSea
volume, choose a new filename and run
`cargo run --locked -p paladin-core --example scratch_volume -- scratch.img`.
Start the GUI with `cargo run --locked -p paladin-gui` and choose
**File → Open ISO...** to open `scratch.img`. Use a copy when testing edits
to an existing image.

## Open a pull request

Keep each change focused. Explain the problem, how the change addresses it
and which checks you ran. For a bug fix, include a regression test when
possible. A screenshot helps reviewers check visible GUI changes.

If you edit the [RedSea specification](REDSEA-SPEC.md), update the root file
and run `python tools/sync_package_docs.py` to refresh the package copies.
Include those changes in the same pull request. Keep disk images, extracted
TempleOS files and build outputs out of the commit.
