# <img src="https://raw.githubusercontent.com/fullread/Paladin/main/paladin-gui/assets/paladin-icon.png" width="40" alt=""> Paladin 1.1.0

Browse and edit **TempleOS RedSea** disk images on Windows and Linux. Preview
compressed HolyC files, export folders, or build a bootable ISO with your own project.
Paladin includes a desktop app, the `paladinfs` command-line tool and a Rust library.

**[1.1.0 release notes](https://github.com/fullread/Paladin/releases/tag/v1.1.0)** · [Windows quick start](#windows-quick-start) · [Linux quick start](#linux-quick-start)

[Desktop guide](#desktop-guide) · [CLI reference](#cli) · [Rust library](#rust-library) · [Build and test](#building-and-testing) · [RedSea specification](REDSEA-SPEC.md) · [Contributing](#feedback-and-contributions)

## Downloads

| Platform | Paladin 1.1.0 | SHA-256 |
| --- | --- | --- |
| Windows x64 | [Windows ZIP](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-windows-x64.zip) | [Windows checksum](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-windows-x64.zip.sha256) |
| Debian 13 amd64 (X11 or Wayland) | [Linux tarball](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-debian-amd64.tar.gz) | [Debian checksum](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-debian-amd64.tar.gz.sha256) |
| Source for both platforms | [Source ZIP](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-source.zip) | [Source checksum](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-source.zip.sha256) |

![Paladin on Windows showing the Demo folder and expanded Directives.HC.Z source on a read-only, bootable TempleOS ISO](https://raw.githubusercontent.com/fullread/Paladin/main/.github/assets/paladin-windows.png)

<details>
<summary>View Paladin on Debian 13 with KDE Plasma</summary>

![Paladin on Debian 13 showing the expanded StartOS.HC.Z source on a read-only, bootable TempleOS ISO](https://raw.githubusercontent.com/fullread/Paladin/main/.github/assets/paladin-debian.png)

</details>

## Windows quick start

The portable build uses Windows OpenGL and requires no installation.
The executables are unsigned. [Verify the ZIP](#windows-code-signing),
extract the entire archive and run `paladin.exe` to
[open your first image](#open-your-first-image).

To try the CLI without an existing disk image, open PowerShell in the extracted
folder. Choose a new filename for the blank RedSea data ISO.

```powershell
.\paladinfs.exe create-iso workspace.iso --size-mib 16
.\paladinfs.exe --image workspace.iso volumes --json
.\paladinfs.exe --image workspace.iso verify
```

## Linux quick start

Use a Debian 13 amd64 desktop with OpenGL and either X11 or Wayland.
Download the archive and its matching `.sha256` file to the same folder.
Check the archive before extracting it.

```sh
sha256sum -c Paladin-1.1.0-debian-amd64.tar.gz.sha256
```

Extract the archive and open a terminal in the folder containing `bin/` and
`share/`. Run `./bin/paladin` to [open your first image](#open-your-first-image)
or `./bin/paladinfs --version` to check the CLI. For menu integration and
the Wayland shield icon, see `START-HERE.txt` in the archive.
If you have the source tree, see [Debian 13 source build](#debian-13-source-build).

## Open your first image

1. Click the splash screen or press a key. Choose **File → Open ISO...**,
   then **Browse...** to select your own TempleOS ISO or raw disk image.
2. Select **Open read-only** to protect the original. If several volumes
   appear, select one. Click **Open** and double-click a file to preview it.
3. Choose **Save as…** to export a file or **Save expanded…** to export the
   decoded bytes of a TempleOS `.Z` archive.

**Writable mounting is the default.** Edits affect the image directly.
On a read-only mount, choose **File → Edit a copy…** to work on a separate
file. The copy has the same amount of free space as the original.

**Adding files to the stock TempleOS 5.03 ISO?** The disc is full.
[Create a larger bootable ISO](#create-an-iso) with a RedSea capacity of
64 MiB to get about 47.5 MiB free.

### Platforms and source builds

Both platforms use the same RedSea library, CLI commands and desktop tools.
Debian 13 amd64 is the Linux reference platform. Other Linux distributions
and the macOS GUI have not been verified.

From a source checkout, run `cargo run --locked --release -p paladin-gui`.
To build the library and CLI independently of the GUI, run
`cargo build --locked --release -p paladin-core`.

Paladin ships without TempleOS disk images or extracted operating system files.
The standard build and tests work without them. Examples using the stock ISO
refer to [TempleOS 5.03](https://templeos.org) from November 20, 2017.
See [release tests with TempleOS fixtures](#release-tests-with-templeos-fixtures)
for the optional reference files.

### Windows code signing

Paladin is free, public-domain software distributed without a commercial
code-signing certificate. Windows may display an unrecognized publisher
warning.

Save the [Windows ZIP](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-windows-x64.zip)
and its [SHA-256 checksum](https://github.com/fullread/Paladin/releases/download/v1.1.0/Paladin-1.1.0-windows-x64.zip.sha256)
in the same folder. Run this command there in PowerShell and compare the
hash with the value in the `.sha256` file before extracting the ZIP.

```powershell
Get-FileHash .\Paladin-1.1.0-windows-x64.zip -Algorithm SHA256
```

You can also [build from source](#building-and-testing).

## Desktop guide

[Find files](#find-files) · [Create an ISO](#create-an-iso) · [Transfer folders](#working-with-a-project-folder) · [Preview and export](#preview-and-export-files) · [Move and copy](#move-and-copy-entries)

### Mount an image

The window opens at up to 1280 × 800 logical pixels and adjusts to smaller
displays. Drag the panel dividers to change the space for the tree, listing
and preview. Scroll the listing horizontally to see columns beyond the pane.

Paladin scans for RedSea volumes on 512-byte boundaries. Each row shows the
byte offset, sector count and TempleOS boot status. Hover over a row for the
reason. **Bootable**, **Not bootable** and **Boot status unknown** use the
same [boot checks as the CLI](#detect-volumes-and-read-boot-fields).
If an editor prevents a stable check, close it and choose **Rescan**.

Paladin selects a single match automatically. If several match, click the
row you want and choose **Open**. You can open any listed volume regardless
of its boot status. You can also choose **Enter offset manually** and type
a decimal or hexadecimal byte offset, even while the scan is running.
When you open a detected volume, Paladin checks the image file's identity and
the selected volume's boot fields, verifies that the volume still fits inside
the image, and probes its root self-record. If a check fails, your current
image stays mounted. Choose **Rescan** to refresh the choices.
The scan is read-only. Writable mounting remains the default and requires
write access. A writable mount holds an exclusive write lock, and edits apply
directly to that image.
If you open the dialog again, **Cancel** returns you to the same folder with
your clipboard intact, even after a failed attempt to open another volume.
In-image CLI conversions use the same lock. Ordinary browsing can continue
and may show concurrent edits. The CLI commands `cat`, `extract`, and `verify`
need a stable read lock. Close the editor before running them. Multiple stable
readers can work together, and an editor can open the image once they finish.
GUI Save As and CLI file exports refuse to overwrite an image another Paladin
session has open for editing.

While browsing read-only, choose **File → Edit a copy…** and pick a new
filename. Paladin copies the entire image, including boot data and any other
volumes, then opens the copy for editing at the same volume offset and folder.
The original stays mounted if you cancel or the copy fails. If another
session is editing the original, close that writer before making the copy.

On a read-only mount, opening a file preview or following a local DolDoc link requires a stable read of the image. Close any active editor before opening the preview. If the selected folder or file has changed, select the current entry and retry.

### Find files

Choose **Edit → Find in Volume…** or press **Ctrl+F**
to search live files and folders. Enter a filename pattern such as `*.HC.Z`
and a folder scope such as `/Kernel`. The default scope `/` searches the whole
volume. Patterns match the entire filename. Use `*` for any number of bytes,
`?` for one byte, and **Ignore case** to match uppercase and lowercase ASCII
letters. The scope uses the folder's stored capitalization.

Press **Enter** or click **Search**. Double-click a result to open its
containing folder and select it. File results also open in the preview,
including the expanded view for valid TempleOS `.Z` archives.

### Create an ISO

Choose **File → Create ISO…**, select a disc type, and save to a new filename.

| Disc type | What to select | Result |
|---|---|---|
| **Blank RedSea data ISO** | A capacity of 1–4095 MiB (default 16 MiB) | Opens an empty RedSea volume for editing. An ordinary ISO reader can extract the volume, including later edits, as `REDSEA.IMG`. The optical headers and directory add 50 KiB to the selected capacity. |
| **Bootable TempleOS ISO** | A bootable TempleOS 5.03 distribution ISO and an optional total RedSea capacity in MiB | Leave the capacity blank to keep the original volume size. With no project folder, that gives a byte-for-byte copy. |
| **Standard data ISO from folder** | A host folder | Writes its files and subdirectories to an ISO 9660 disc with Joliet filenames. Open it with your operating system or an archive reader. Click **Done** in Paladin to return to the previous workspace. |

The stock TempleOS 5.03 ISO has no free space. To make a larger copy,
select **Bootable TempleOS ISO** and use **Choose source ISO…** to select
the original. Enter `64` in **RedSea capacity (MiB)**. Click **Create and open…**
and save under a new name. The new volume has about 47.5 MiB free before import.

Bootable builds need a stable template for the entire copy. If Paladin has the template open for editing, close that mount or reopen it read-only before building. This also applies to resized discs and saved recipes.

The standard ISO writer includes empty files and folders. Joliet preserves
case, but names in one directory must remain distinct when uppercased.
Each name can contain up to 64 UCS-2 characters. Encoded paths can use up to
240 bytes, counting one separator per component. The primary ISO directory
supplies uppercase 8.3 aliases. Paladin accepts up to 65,535 directories and
eight directory levels including the root. It rejects symbolic links, Windows
reparse points and files larger than 4 GiB minus one byte. You can save the
ISO inside its source folder.

### Working with a project folder

Check the free space in the status bar before importing. For the stock
TempleOS 5.03 ISO, [create a larger bootable ISO](#create-an-iso) first.

For a Git project, copy the files you want to import into a separate folder.
Leave out directories whose names start with a dot, such as `.git` and
`.github`. Paladin rejects these directory names anywhere in the tree
because TempleOS skips them during disk checks.

Open the destination image for editing and drag the project folder onto
`Home` in the tree or listing. Dropping onto empty space or choosing
**File → Import folder…** imports into the current directory. The import
creates a new folder under its original name, including nested and empty
directories. An existing live name or an invalid RedSea filename stops
the import. Files retain their stored bytes, including existing `.Z` archives.

Folder import streams each file into the staged image. For imports and recursive Paste, Paladin keeps up to 1 MiB of journal data in memory and spills larger journals to the host temporary directory. On a fully backed image, allow roughly twice the bytes being written for the original and replacement sector data. Large directory trees also need memory for their file records and allocation map. The GUI can be busy until the transfer finishes.

Right-click a live directory and choose **Export folder…**, or use **File → Export current folder…** for the open directory. Choose a new host folder name. Export preserves the live tree and reports filenames that collide or cannot be represented on the host.

On a read-only mount, Paladin checks the folder again after you choose the destination and holds a shared read lock through export. If another Paladin session is editing the image, close that editor and retry. If the folder moved or the selected record changed, reopen the folder and select it again.

To compare folders, right-click a live image folder in the tree or listing and choose **Compare with host folder…**. You can also right-click the tree root (`/`) to compare the whole volume. Pick the corresponding host folder. The report lists differing relative paths and marks each as **Only in image**, **Only on host**, **Different stored bytes**, or **File/folder mismatch**.

Comparison is read-only in either mount mode. It compares live entries by exact, case-sensitive name, file or folder type, and stored file bytes, including `.Z` archives. The report includes empty folders. A host link, special file, or read error stops the scan and appears in the dialog. If another Paladin session is editing the image, close that editor before comparing from a read-only mount.

### Check space and verify a volume

The status bar shows the total space and largest contiguous run marked free in the allocation bitmap. A RedSea file needs a single run large enough for its stored bytes. Growing the parent directory can consume space first, and the writer rejects a run that overlaps a live entry. Use **View → Verify volume…** to check directory references, the allocation bitmap, and native TempleOS boot references. The dialog shows each issue's message and its path when available. To see the recorded cluster for issues that have one, close any writable mount and run `paladinfs --image disk.img verify --json`.

The right side of the status bar shows whether the selected volume has a recognized TempleOS boot path. **Bootable** means the native ISO boot structures or installed hard-disk loader and live kernel references passed inspection. **Not bootable** means no loader was found or a recognized boot path failed validation. **Boot status unknown** indicates unfamiliar boot code or an unavailable inspection. Hover over the indicator for details. This check does not start the operating system or check the disk's partition selection.

After closing an external editor, click **Refresh space** on the read-only mount to reread the allocation bitmap and boot status. You can also reopen **Verify volume…** to run a fresh check. Each scan holds a shared read lock. You can run verification directly in the session that owns the writable mount.

Open **View → Allocation map…** to see how those sectors are distributed. Hover over a block to see its RedSea sector range and counts of free, allocated, and boot or bitmap sectors. Click a block to zoom in, use **Back** to zoom out, or choose **Show run** to inspect the largest contiguous free range. Soft-deleted files whose allocations are retained still count as allocated.

### Building and booting a custom distribution

[Prepare your project folder](#working-with-a-project-folder) before building.
In **File → Create ISO… → Bootable TempleOS ISO**, select the distribution, set a capacity, and click **Choose project folder…**. Set **New folder inside the ISO** to a path such as `/Home/MyProject`. Its parent must already exist. **Save recipe…** records those settings as JSON. **Load recipe…** restores them for the next build. Each build imports the current host contents into a fresh copy of the template.

**Create and open…** builds the ISO in a temporary file and opens it once the import and boot checks succeed. A failed rebuild preserves the previous output.

To replace a previous output, first choose **File → Close Volume** if this window has that ISO or a hard link to it mounted, even read-only. Close any other session editing the output. A separate distribution template can stay mounted read-only. Then open **File → Create ISO…**, load the recipe, enable **Allow replacing the selected output ISO**, and choose the previous output.

With a bootable TempleOS ISO open, choose **File → Boot in QEMU…**.
This action boots from a virtual CD. A raw disk image can show **Bootable**
in the status bar and still require a hard-disk setup in QEMU.

Paladin looks for the x86-64 QEMU system emulator on your `PATH`. On Windows it also checks the usual installation folder. If the search fails, select the executable when prompted. QEMU starts with the ISO as a read-only CD, 512 MiB of memory, two CPUs, and networking disabled. Close the VM window to resume edits.

### Add files and inspect timestamps

The listing and file preview show modification times as `YYYY-MM-DD HH:MM:SS`,
using the clock time stored on the image. All-zero timestamps, which Paladin
writes for new entries, appear as **Not recorded**.

Choose **File → New File...** to open the **Add file** dialog. Select **Compress as TempleOS .Z** to encode the selected host file. The dialog shows the stored archive name. When expansion would produce a different filename from the one you entered, it also shows that name before you create the archive. Ordinary imports and drag-and-drop copy the host bytes directly, including already encoded archives.

Choose **File → Import files…** to select one or more host files for the current writable folder. Paladin keeps their original names and bytes. If an import fails, for example because a name already exists, Paladin continues with the other files and shows the results for the whole batch. Successful imports remain in the image.

On Linux, a filename can contain bytes outside UTF-8. The listing and tree
show those bytes as escapes such as `\xFE`. In **Add file**, leave the name
field blank when prompted to keep the original bytes, or type a new name.
On X11, a single non-UTF-8 path can prevent an entire drag from reaching
Paladin. Use **File → Import files…** with a picker that supports these
names, or **Import folder…** to bring in the containing folder. Native
Wayland drops preserve the original bytes in local file URIs.

The **Add file** dialog, **Import files…** and drag-and-drop check the destination name and available contiguous space before reading a stored file's contents. With compression selected, Paladin encodes to a temporary file and allocates space for the resulting archive. A compressible host file can therefore fit even when its original size exceeds the largest free run.

### Preview and export files

Double-click a live file in the directory listing to open its preview. If Paladin cannot read the stored bytes, the preview shows the filename and the read error. On a TempleOS archive, **Expanded** shows the decoded bytes and **Stored archive** shows the on-disk bytes, starting with the archive header. Byte offsets count from zero in the selected view.

Plain `.DD` files and expanded `.DD.Z` files open in **Document** view with DolDoc headings, colors, and local links. A file link prefers the exact filename and can also resolve its compressed name. For example, after you compress `README` to `README..Z`, a link to `README` opens its expanded contents. Paths beginning with `~/` start in `/Home` on the mounted volume.

Click a line link (`FL`) to jump to a one-based line, an anchor link (`FA`) to jump to the exact named anchor, or a find link (`FF`) to jump to matching text. Find links match ASCII letters case-insensitively. An occurrence suffix such as `:2` selects the second matching text entry. Plain-text links (`PI`, `PL`, `PF`) display the native text, including literal markup. For example, `FL:Guide.DD,12` opens line 12 of `Guide.DD` or its compressed counterpart.

The preview starts at the destination, even beyond the first MiB, and displays up to one MiB at a time. Document searches stop at the first NUL before binary attachments. A single DolDoc markup command larger than one MiB produces an error during a destination search. If the destination is missing, the source stays open and the preview shows the error. **Hex** is available for every byte range. **Text** is available when the range contains valid UTF-8 or a native plain-text link opened that representation.

### Choose a byte range and navigate pages

Enter a decimal starting offset in **Skip bytes**, enter the maximum number to display in **Keep bytes**, and click **Apply**. For example, to inspect the 16 bytes just after the first MiB of `/Adam/AutoComplete/ACDefs.DATA.Z` on the stock ISO, enter `1048576` and `16`. In **Hex**, the first row starts at `00100000` in either view.

A blank skip starts at byte zero. A blank keep displays up to one MiB from that offset, which is also the maximum for larger requests. Keeping zero bytes or skipping to or past the end gives an empty view. Each archive tab remembers its own range while the file is open. If a range cannot be read, the previous contents stay on screen.

The one-MiB limit applies to the displayed page. **Stored archive** reads the sectors covering the selected range. **Expanded** needs the whole stored archive and decodes LZW data from the beginning through the requested page. On a read-only mount, each new expanded page rereads the archive.

Use **Previous** (Page Up) and **Next** (Page Down) to move by the applied page size. In the 16-byte example above, Page Down advances to hex offset `00100010`. **First** (Home) jumps to byte zero. **Last** (End) jumps to the page containing the final byte. The shortcuts work in both Hex and Text, including after you click the preview contents. While you edit **Skip bytes**, **Keep bytes**, or **Go to page**, those fields keep their usual keyboard controls.

**Page X of Y** shows the current page and total for the active stored or expanded view. Press **Ctrl+G** to focus **Go to page**, type a page number starting at 1, and press **Enter** or click **Go**. For a 35-byte file with 16-byte pages, entering `3` shows bytes 32 through 34 and the counter reads **Page 3 of 3**. To cancel while editing the page number, press **Escape** to clear the field and resume keyboard navigation on the current page.

Paging updates **Skip bytes** and keeps the same step even when the final page is short. Apply any edits that change the range before paging. **Previous** stops at byte zero, **Next** stops on the last page, and a zero-byte page disables paging.

### Save the whole file or a range

To export, choose **Save as…** for a plain file. Archive previews offer **Save expanded…** or **Save archive…**, depending on the active view. The export dialog starts with its own blank **Skip bytes** and **Keep bytes** fields, so saving defaults to the entire selected representation even after inspecting a narrower range. A blank skip means zero, and a blank keep means through the end. Keeping zero bytes or skipping to or past the end saves an empty host file. Hex and Text both export the same bytes.

Choose **Save as…** in the range dialog to pick a host destination. On a read-only mount, Paladin rechecks the folder and file after the picker closes and holds a shared read lock through export. If the file moved or changed, reopen its preview before saving. Cancelling the destination picker returns to the range dialog with your entries intact. Choose **Cancel** there to close it.

### Compress and decompress files

To convert a live file inside a mounted image, right-click it in the tree or directory listing and choose **Compress** or **Decompress**. Confirm the dialog with its defaults to convert the whole file. Compression renames `Notes.TXT` to `Notes.TXT.Z` and `README` to `README..Z`. Decompression removes one archive layer. In-image compression refuses a name such as `README.` because expanding `README..Z` would lose its trailing dot. Rename the file before compressing it.

To convert a range, enter a starting offset in **Skip bytes** and a maximum byte count in **Keep bytes**. A blank skip starts at byte zero. A blank keep includes all remaining bytes. Compression counts bytes in the source file. Decompression counts bytes in the expanded contents. For example, decompressing `/Apps/Span/Install.HC.Z` from the stock ISO with a skip of `9` and a keep count of `4` produces `Install.HC` containing `Span`.

**A successful conversion replaces the file in the image and discards all bytes outside the selection.** Its modification time is preserved. A zero-byte limit or a skip at or beyond the end produces an empty file on decompression or a valid 17-byte archive on compression. Decompression checks archive codes through the end of the requested range. If decoding that range fails, the destination name is taken, or the result cannot fit in contiguous sectors, Paladin reports the error and keeps the original file.

TempleOS recognizes archive names such as `Notes.TXT.Z` and `README..Z`. If a proposed filename changes how TempleOS reads the file or how Paladin previews it, the Rename dialog explains both outcomes before you choose **Rename without converting**. Renaming preserves the stored bytes and compression flag. Use **Compress** or **Decompress** to convert the contents.

### Inspect deleted entries

Choose **View → Show deleted** to see soft-deleted files and folders alongside
live entries in the tree and directory listing. Select a deleted entry to
inspect its name, attributes, cluster, size, modification time, and the eight
original timestamp bytes in disk order. Deleted
folders appear as leaves because their former clusters may have been reused.
**File → Open ISO...** starts with deleted entries hidden. **Edit a copy** carries
the current **Show deleted** setting into the writable copy.

### Move and copy entries

Drag a filename or folder onto a folder in the tree or listing to move it.
Dropping onto the listing's `..` row moves the entry into the parent of the
displayed directory. Dropping onto the tree's `/` label moves it to the root.
In the listing, Alt+drag on a filename selects its text.

Cut/Paste and drag both use the same move operation. If a move fails and
Paladin restores the original entries, you can keep editing the open folder.
If it reports that rollback also failed, the mount blocks further writes.
Reopen and inspect the image before editing it again.

To copy a folder and its contents, right-click it in the tree or listing and
choose **Copy**. Right-click a destination in the tree (including `/`) and
choose **Paste here**, or open the destination and choose **Edit → Paste**.
The destination must be outside the source folder and must have the name free.
If a paste fails, the folder stays on the clipboard so you can try another destination.

Folder names that Paladin writes must start with a character other than a period. TempleOS disk repair can reclaim folders such as `.config` because its recursive scan skips them. You can browse an existing `.config` in the GUI, rename it to `config`, or inspect its contents with `paladinfs --image disk.img ls /.config --json`. A recursive copy also checks each live folder name inside the source. File names such as `.profile` are supported.

When sharing files with TempleOS, avoid a trailing space in a name. Paladin preserves it on disk, but TempleOS trims the path before reading or writing a file. For example, a path ending in `Notes` followed by a space can select `Notes`. Spaces inside a name such as `My Notes` work normally.

## Rust library

### Read an archive from an ISO

```rust
use std::path::Path;
use paladin_core::{EntryVisibility, RedSeaImage, open_image_for_stable_read, walk::read_children};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The stock ISO's RedSea volume begins at byte offset 0xB000.
    let file = open_image_for_stable_read(Path::new("Tos_distro_2017.11.20_19-52.iso"))?;
    let mut img = RedSeaImage::mount(file, 0xB000)?;
    let root = img.boot().root_clus;
    for entry in read_children(&mut img, root, EntryVisibility::LiveOnly)? {
        println!("{} ({} bytes)", entry.name_str(), entry.size);
    }

    let archive = img.open("/Kernel/KMain.HC.Z")?;
    let bytes = paladin_core::compression::decompress(&archive)?;
    println!("KMain.HC expands to {} bytes", bytes.len());
    Ok(())
}
```

For entry-based reads, pass a current live regular file from the same volume. `read_file`, `read_file_prefix`, and `read_file_range` use the supplied cluster and size. A deleted record can point to sectors another file now occupies. After an edit, resolve the entry again before reading it.

### Create a volume in memory

```rust
use std::io::Cursor;
use paladin_core::{RedSeaFormatter, RedSeaImage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A 2 MiB image has 4096 sectors and starts at offset zero.
    let mut source = Cursor::new(vec![0; 2 * 1024 * 1024]);
    RedSeaFormatter::format(&mut source, 4096, 0, 0)?;
    let mut img = RedSeaImage::mount(source, 0)?;

    let docs = img.mkdir(b"Docs")?;
    let docs = img.add_file_in_with_parent(docs, b"README", b"Hello, RedSea.")?;
    img.add_compressed_file_in_with_parent(docs, b"Notes.TXT.Z", b"Hello, TempleOS.")?;

    // Duplicate the folder and its contents under a new name in the root.
    let root = img.boot().root_clus;
    img.copy_dir_in(root, b"Docs", root, b"DocsBackup")?;
    Ok(())
}
```

When adding several entries to the same directory, carry forward the parent
cluster returned by `add_file_in_with_parent` or `mkdir_in_with_parent`.
A full directory can move to a new extent. The latter method returns
`(parent_cluster, child_cluster)`.

## CLI

The commands below use `paladinfs` on your `PATH`. From the extracted folder,
use `.\paladinfs.exe` in PowerShell or `./bin/paladinfs` on Linux.
Run `paladinfs --help` for the complete syntax.

**Git Bash on Windows** can rewrite RedSea paths such as `/` and `/Kernel`
before passing them to `paladinfs.exe`. Prefix the command with
`MSYS2_ARG_CONV_EXCL='*'` to disable conversion for all arguments in that
command only. Use relative or Windows-style paths for host files.

This example reads the root directory of the image created in the
[Windows quick start](#windows-quick-start). Run it from the extracted folder.

```bash
MSYS2_ARG_CONV_EXCL='*' ./paladinfs.exe --image workspace.iso stat / --json
```

| Task | Commands |
| --- | --- |
| Choose a volume | [`volumes` and `info`](#detect-volumes-and-read-boot-fields) |
| Inspect entries | [`ls`](#list-a-directory-and-read-metadata), [`stat`](#inspect-a-single-entry), [`tree`](#read-a-directory-tree), [`find`](#find-files-and-directories) |
| Read file contents | [`cat` and `extract`](#read-and-extract-files) |
| Convert archives | [In an image](#convert-a-file-in-an-image) or [on the host](#convert-host-files) |
| Check a volume | [`space` and `verify`](#space-and-verification) |
| Build discs | [`create-iso` and `build-iso`](#create-and-rebuild-isos) |

Run `paladinfs --version` (or `paladinfs -V`) to check your copy. This build prints `paladinfs 1.1.0`.

### Create and rebuild ISOs

These examples create a blank RedSea ISO, a bootable TempleOS copy and a standard data ISO using three new output paths.

```sh
paladinfs create-iso data.iso --size-mib 64
paladinfs create-iso my-templeos.iso --boot-from Tos_distro_2017.11.20_19-52.iso --size-mib 64
paladinfs create-iso documents.iso --from-folder ./documents --json
```

Each command requires a new output filename. Omitting all source and size options creates a 16 MiB RedSea volume. With `--boot-from`, omit `--size-mib` for an exact copy. Supplying a size sets the total RedSea capacity, including existing files and filesystem metadata. It must be at least the original volume size and at most 4095 MiB. A resized bootable ISO has 44 KiB of headers before the RedSea volume. A blank RedSea data ISO adds 50 KiB in total.

Add `--json` to any mode to print `kind` (`redsea`, `bootable`, or `standard`) and `output_path`. Blank RedSea discs and bootable discs created with an explicit capacity also report `volume_offset_bytes` and `volume_size_bytes`.

A GUI build recipe can also be written by hand. Relative `template` and `project_folder` paths resolve from the recipe's directory. When saving a recipe, the GUI records inputs beneath that directory as relative paths and inputs elsewhere as absolute paths. Update those absolute paths if the inputs move. A relative output path on the command line resolves from the working directory.

To share a project between Windows and Linux, keep both inputs under the
recipe directory. Paladin saves relative paths with forward slashes, such as
`media/TOS_Distro.ISO`. Preserve the spelling and case of each filename.
For an older recipe with Windows separators, load it and save it again on
Windows before moving the folder. Linux treats a backslash as part of a filename.

```json
{
  "template": "Tos_distro_2017.11.20_19-52.iso",
  "capacity_mib": 64,
  "project_folder": "MyProject",
  "destination": "/Home/MyProject"
}
```

```sh
paladinfs build-iso build.json custom.iso
paladinfs build-iso build.json custom.iso --replace --json
paladinfs --image custom.iso space --json
paladinfs --image custom.iso verify --json
```

When the output is also a project file, `--replace` first checks that it is a bootable TempleOS ISO. A successful rebuild imports the current project contents and excludes the previous ISO. The check also applies when the output is a hard link to a project file.

### Space and verification

`space` reports volume capacity, total bytes marked free in the bitmap, and the size of its largest free extent in bytes. Treat that extent as an estimate when planning an import. Directory growth and live ownership checks can reduce the available space. `verify` returns a nonzero exit status for a failed check. Its JSON includes the issue count and up to 256 diagnostics. Use the GUI verifier if Paladin already has the image open for editing. Omit `--json` for human-readable output.

A `directory_size_mismatch` issue gives the directory path, the size recorded in its parent entry, and the size recorded in its own first slot. Both values are in bytes. Verification uses the self-record size to scan the directory and account for its sectors. A `duplicate_name` issue identifies two live entries in the same directory with identical filename bytes and gives both slot numbers. A live entry can reuse a soft-deleted entry’s name. A `missing_directory_terminator` issue identifies a directory with no zero-name marker within its declared capacity. An `invalid_directory_parent` issue identifies a non-root directory whose second slot does not contain a live `..` directory record. Allocated bytes without a live reference are reported separately because they can belong to soft-deleted files.

An `invalid_directory_capacity` issue gives the path, cluster and declared byte count when a directory's size is zero, negative or not a whole number of 512-byte sectors.

Autodetection skips a volume if the root directory's self-record and the boot record disagree about the root cluster. Supply the boot record's known byte offset to inspect that volume. Use `0` for a standalone image or substitute the offset in the current image, such as `0xB000` for the stock ISO.

```sh
paladinfs --image disk.img --offset 0 info --json
paladinfs --image disk.img --offset 0 stat / --json
paladinfs --image disk.img --offset 0 verify --json
```

Compare `root_clus` from `info` with `clus` from `stat`. With the same explicit offset, `ls /` and `tree /` report a mismatch before printing entries.

### Convert a file in an image

To convert a live file inside a RedSea image, give `--image` and the file's path within the volume. These commands replace the file in its current directory and preserve its modification time. If another live entry has the destination name, both entries stay intact. For images with several volumes, put `--offset BYTES` before the command to select one.

```sh
paladinfs --image disk.img compress /Docs/Notes.TXT
paladinfs --image disk.img decompress /Docs/Notes.TXT.Z
```

By default, each in-image command prints the resulting absolute path followed by a newline on stdout. The first example prints `/Docs/Notes.TXT.Z`. On failure, the command exits with a nonzero status and writes a diagnostic to stderr. If another Paladin process holds the image's write lock, the command fails immediately.

Both commands convert the whole file by default. Use `--skip-bytes N` to start at zero-based byte offset N and `--max-bytes N` to select up to N bytes from there. Both accept nonnegative decimal integers. Omit the limit to include all remaining bytes. Compression selects stored input bytes and archives them. Decompression selects expanded bytes and writes them to the replacement file.

**A successful ranged conversion discards the bytes outside the selection.** Ranged decompression validates archive codes through the requested end. If the range stops early, conversion can succeed even when a later code is corrupt. A range reaching EOF validates the full archive. A zero limit or a skip at or beyond EOF selects an empty range, producing a 17-byte archive on compression or a zero-byte file on decompression.

Add `--json` to get one JSON object on stdout after conversion. Both paths are absolute within the volume. `stored_size_before` is the complete original member's size and `stored_size_after` is the replacement's size. Both include any archive header and exclude sector padding.

For example, if `disk.img` contains the 34-byte `/Apps/Span/Install.HC.Z` from the stock ISO, this command replaces it with `/Apps/Span/Install.HC` containing the four bytes `Span`.

```sh
paladinfs --image disk.img decompress /Apps/Span/Install.HC.Z --skip-bytes 9 --max-bytes 4 --json
```

```json
{"original_path":"/Apps/Span/Install.HC.Z","resulting_path":"/Apps/Span/Install.HC","stored_size_before":34,"stored_size_after":4}
```

### Convert host files

To convert standalone host files, supply the input and output paths. By default, both commands write a byte count and the destination path to stderr and leave stdout empty.

`paladinfs compress INPUT OUTPUT [--skip-bytes N] [--max-bytes N] [--json]` archives the whole input file by default. Use `--skip-bytes` to start at a zero-based byte offset in the host file and `--max-bytes` to limit how many bytes to compress from there. Both accept nonnegative decimal integers. Without a limit, compression continues to EOF. A zero limit or a skip at or beyond EOF produces a valid 17-byte archive that expands to an empty file.

```sh
paladinfs compress src-terry/Apps/Span/Install.HC span.txt.Z --skip-bytes 9 --max-bytes 4 --json
```

With `--json`, a successful conversion writes one JSON object followed by a newline to stdout. For compression, `input_size_bytes` counts the selected input bytes and `output_size_bytes` counts the complete archive, including its header. This example archives the four bytes `Span`.

```json
{"input_path":"src-terry/Apps/Span/Install.HC","output_path":"span.txt.Z","input_size_bytes":4,"output_size_bytes":21}
```

`paladinfs decompress INPUT OUTPUT [--skip-bytes N] [--max-bytes N] [--json]` expands the whole archive by default. For decompression, the skip and limit apply to expanded bytes. An empty range creates or replaces the output with an empty file. The decoder validates the archive header and the codes through the end of the requested range. A range reaching EOF validates the whole archive.

```sh
paladinfs decompress src-terry/Apps/Span/Install.HC.Z span.txt --skip-bytes 9 --max-bytes 4 --json
```

For ranged decompression, `input_size_bytes` counts the complete archive and `output_size_bytes` counts the expanded bytes saved. This command reads the 34-byte archive from the extracted TempleOS tree and saves `Span` to `span.txt`.

```json
{"input_path":"src-terry/Apps/Span/Install.HC.Z","output_path":"span.txt","input_size_bytes":34,"output_size_bytes":4}
```

Paths keep the spelling supplied on the command line. A path that cannot be represented as a Unicode string is reported as `{"Unix":[...]}` with its raw bytes or `{"Windows":[...]}` with its UTF-16 code units. For a filename that matches an option, use a path such as `./--skip-bytes`.

### Read and extract files

Use `cat PATH` to write file bytes to stdout or `extract PATH OUTPUT` to save them to a host file. Both commands hold a shared read lock from volume selection through the content read. Close any Paladin editor on the source image before running them. They read stored bytes by default. Add `--decompress` to read expanded contents.

Both commands accept `--skip-bytes N` to start at zero-based byte offset N and `--max-bytes N` to limit how many bytes are returned from there. Both options accept nonnegative decimal integers up to 18446744073709551615. Without a skip, reading starts at byte zero. Without a limit, it continues to the end of the file. A skip at or beyond the end, or a limit of zero, yields empty contents.

Once the file is located, a stored range reads only the sectors containing the requested bytes. With `--decompress`, both options count expanded bytes. Paladin loads the archive and decodes from the beginning through the end of the requested range. Reaching the end of the file validates the full archive.

Add `--json` to `cat` to get one object with the resolved absolute `source_path`, the number of returned bytes in `byte_count`, and those bytes in `contents_base64`. The encoding uses standard base64 with padding as needed and no line breaks. For a root member named like an option, use an absolute path such as `/--max-bytes`.

On the stock ISO, `paladinfs --image Tos_distro_2017.11.20_19-52.iso cat Apps/Span/Install.HC.Z --decompress --skip-bytes 9 --max-bytes 4 --json` returns the four expanded bytes starting at offset 9, `Span`.

```json
{"source_path":"/Apps/Span/Install.HC.Z","byte_count":4,"contents_base64":"U3Bhbg=="}
```

`extract PATH OUTPUT [--decompress] [--skip-bytes N] [--max-bytes N] [--json]` creates or replaces the destination with the selected bytes. A successful empty range leaves a zero-byte destination. To save the four bytes from the example above, run this command.

```sh
paladinfs --image Tos_distro_2017.11.20_19-52.iso extract /Apps/Span/Install.HC.Z span.txt --decompress --skip-bytes 9 --max-bytes 4 --json
```

By default, `extract` prints the byte count and destination to stderr and leaves stdout empty. Add `--json` to get one JSON object on stdout after the output file has been written. The example above produces this report.

```json
{"source_path":"/Apps/Span/Install.HC.Z","output_path":"span.txt","bytes_written":4}
```

`source_path` is the absolute path in the image. `output_path` preserves the supplied host path using the same encoding as standalone conversion. For a host filename that matches an option, use a path such as `./--skip-bytes`. `bytes_written` counts the bytes saved to the destination after applying the skip and limit.

`paladinfs --image disk.img extract /Docs/README README.txt` writes the member
to a temporary file in the destination directory and publishes it when the
write completes. Extraction follows a destination symlink. Replacing an existing
regular file creates a new file at that path, so other hard links retain the old
contents. The new file can inherit host ownership or access controls from the
destination directory. An output that refers to the input image is rejected.

### Detect volumes and read boot fields

`paladinfs --image disk.img volumes` scans 512-byte boundaries and lists every
detected RedSea volume in order of starting offset. Each row shows the
hexadecimal byte offset, decimal byte size and TempleOS boot status. Omit
`--offset` to see all volumes without selecting one first.

For scripts, `paladinfs --image disk.img volumes --json` writes an array.
Each object contains integer `offset` and `size` fields in bytes, plus
`boot_status` and `boot_detail`. An image with no matches yields `[]` in JSON
or just the column headers in text. The stock 2017 TempleOS ISO produces
the following result.

```json
[
  {
    "offset": 45056,
    "size": 17301504,
    "boot_status": "bootable",
    "boot_detail": "TempleOS ISO boot catalog, loader and kernel references passed inspection."
  }
]
```

Other commands use the same scan to select a volume. When the scan
finds one volume, the command runs on that volume. If several match, it
lists their byte offsets and exits. Rerun the command with `--offset` before the
subcommand to select one. If no volume is found, you can supply a known byte
offset the same way. Explicit offsets skip the scan and accept decimal or
`0x`-prefixed hexadecimal values.

`paladinfs --image disk.img info` shows the selected volume's boot sector
fields and boot status. Add `--json` for one object. Both commands use the
same per-volume check as the GUI. Use `boot_status` in scripts and
`boot_detail` for a human-readable explanation.

| Text | JSON `boot_status` | Meaning |
| --- | --- | --- |
| Bootable | `"bootable"` | The native ISO boot structures or installed partition loader and their kernel references passed inspection. |
| Not bootable | `"not_bootable"` | No loader was found, or a recognized boot path failed validation. |
| Unknown | `"unknown"` | The boot code is unfamiliar or Paladin could not complete the check. |

The check does not execute the loader. If another Paladin session holds the
image open for editing, `volumes` and `info` can still report readable
metadata with `"unknown"`. Close the editor and rerun the command for a
stable reading. An inconclusive check on one volume leaves the other rows
in the listing. All three statuses are successful reports. Scan errors and
errors selecting or mounting a volume for `info` still produce a nonzero exit status.

In `info`, `sects` and `bitmap_sects` count 512-byte sectors. `drv_offset`,
`root_clus`, `data_area`, and `volume_end` are sector numbers on the original
medium, with `volume_end` one past the last sector. `size_bytes` is the volume
size in bytes (`sects × 512`). `unique_id` is a string with `0x` followed by
16 lowercase hexadecimal digits.

### List a directory and read metadata

`paladinfs --image disk.img ls [PATH] [--include-deleted] [--deleted-only] [--json]`
lists the immediate entries of a live directory in disk order. The path defaults
to `/`. By default, `ls` shows live entries. Use `--include-deleted` for both
live and soft-deleted records, or `--deleted-only` for soft-deleted records alone.
With both flags, `--deleted-only` takes precedence. The listing skips the
directory's self-entry and parent link.

For example, `paladinfs --image disk.img ls /Home --deleted-only --json` returns
an array of deleted records from `/Home`, or `[]` if it contains none. A deleted
record has bit `0x0100` set in its numeric `attr` field and is marked with `X`
in the text listing's attribute column. Flags can appear before or after the path.

`ls`, `stat`, `find`, and `tree` include these fields in each JSON entry.

| Field | Meaning |
| --- | --- |
| `name` | UTF-8 display name, with invalid byte sequences replaced by `�`. |
| `name_bytes` | Original filename bytes as an array of integers, excluding the terminator and padding. |
| `kind` | `"file"` or `"directory"`. |
| `attr` | Unsigned 16-bit RedSea attribute mask. |
| `clus` | Stored starting sector on the original medium. On a live zero-byte regular file, `-1` or `0` means there is no data extent. |
| `size` | Stored file size in bytes, including the header for an archive. For a directory this is its allocated byte capacity, including structural entries and unused slots. |
| `datetime` | Raw eight-byte RedSea `CDate` timestamp as an array of integers in on-disk order. |
| `datetime_readable` | Recorded modification time as a `YYYY-MM-DD HH:MM:SS` string, or `null` when all eight bytes are zero. RedSea timestamps carry no time zone. |

Paladin assigns one sector to a new empty file and records its positive cluster.
TempleOS disk repair counts a zero-byte file as occupying zero sectors and can
clear that allocation bit while leaving the stored cluster in place. Paladin's
verifier reports `live_marked_free` if it finds the bit clear.

For example, `/StartOS.HC.Z` on the 2017 TempleOS ISO has `"datetime":[101,124,232,225,92,62,11,0]`
and `"datetime_readable":"2017-06-16 21:10:44"`.

### Inspect a single entry

`paladinfs --image disk.img stat PATH [--include-deleted] [--deleted-only] [--json]` prints
metadata for one live file or directory by default. Use `/` for the root
directory, whose stored name is `.`. Flags can go before or after the
required path. With `--json`, the result is one object with the fields above.

`--include-deleted` prefers a live match and falls back to the first soft-deleted
record with the same name in disk order. Use `--deleted-only` to select that
deleted record even when a live entry has reused its path.

```sh
paladinfs --image disk.img stat /Home/Notes.HC --deleted-only --json
```

Both flags apply only to the final component. Every parent directory must be
live. With both flags, `--deleted-only` takes precedence. It returns an error
when no deleted record matches, including for the volume root.

### Find files and directories

`paladinfs --image disk.img find PATTERN [--under PATH] [--min-depth N] [--max-depth N] [--min-size BYTES] [--max-size BYTES] [--modified-on DATE] [--modified-between START_DATE END_DATE] [--modified-after TIME] [--modified-before TIME] [--modified-set] [--modified-unset] [--include-deleted] [--deleted-only] [--has-attr FLAGS] [--lacks-attr FLAGS] [--type file|dir] [--ignore-case] [--json]`
searches the contents of a directory recursively. The starting directory defaults
to `/`. Use `--under /Kernel` to search entries inside `/Kernel` and its
subdirectories. Give the directory path with its stored capitalization, even
with `--ignore-case`. Use `--type file` or `--type dir` to filter matches by type.

`--min-depth N` and `--max-depth N` set inclusive bounds measured from the
starting directory. It sits at depth 0, and matches begin with its immediate
entries at depth 1. The minimum defaults to 0 and the maximum is unlimited.
Use `--min-depth 2 --max-depth 2` to return only entries exactly two levels down.
Both bounds take nonnegative integers. A minimum greater than the maximum is an error.

`--min-size BYTES` and `--max-size BYTES` filter files by their stored size in
bytes. Each bound accepts a nonnegative decimal integer and includes its endpoint.
Use either bound alone for an open-ended range or set both to the same value
for an exact size. A minimum greater than the maximum is an error. With either
size flag, `find` still descends into directories and returns only files.
Combining a size flag with `--type dir` yields no matches.

`--modified-after TIME` and `--modified-before TIME` match files and directories
whose recorded modification times fall strictly after or before the given
bound. Comparisons use the same whole seconds shown in `datetime_readable`.
Use `YYYY-MM-DD` for midnight, or give the clock time as `YYYY-MM-DDTHH:MM:SS`
or a quoted `'YYYY-MM-DD HH:MM:SS'`. All times use the image's clock without
a time zone. Equal bounds yield no matches. An after bound later than the
before bound is an error.

`--modified-on DATE` accepts a date alone (`YYYY-MM-DD`) and matches the whole
recorded RedSea calendar day, including midnight. Combine it with
`--modified-after` or `--modified-before` to narrow the search within that day.

`--modified-between START_DATE END_DATE` takes two `YYYY-MM-DD` dates and
includes every recorded time from midnight on the first day through the end
of the last day. Using the same date twice is equivalent to `--modified-on`.
A start date later than the end date is an error. Entries must satisfy every
supplied filter.

This command lists `.HC.Z` files modified from June 1 through June 30,
2017, as JSON.

```sh
paladinfs --image disk.img find '*.HC.Z' --type file --modified-between 2017-06-01 2017-06-30 --json
```

`--modified-set` finds files and directories with at least one nonzero byte in
their eight-byte `datetime` field. Each match has a `datetime_readable` string
in JSON. Combine it with date bounds or other filters. For example, this lists
files under `/Home` with a recorded modification time.

```sh
paladinfs --image disk.img find '*' --under /Home --type file --modified-set --json
```

`--modified-unset` finds files and directories whose eight `datetime` bytes
are all zero. These entries have `null` in the JSON `datetime_readable` field.
Combining `--modified-unset` with `--modified-set`, `--modified-on`, `--modified-between`,
`--modified-after`, or `--modified-before` yields no matches because those
filters require a recorded time. This example lists directories under
`/Home` with an unset timestamp.

```sh
paladinfs --image disk.img find '*' --under /Home --type dir --modified-unset --json
```

`--has-attr FLAGS` requires every listed attribute to be set. `--lacks-attr FLAGS`
requires every listed attribute to be clear. Repeat either option or separate
values with commas, as in `--has-attr compressed,contiguous`. Use names or
unsigned 16-bit decimal or hexadecimal masks such as `3072` or `0x0C00`.
Requiring and excluding the same bit yields no matches.

The attribute names are `read-only`, `hidden`, `system`, `vol-id`, `dir`,
`archive`, `deleted`, `resident`, `compressed`, `contiguous`, and `fixed`.
Names are case-insensitive and accept underscores in place of hyphens.

`find` returns live entries by default. Use `--include-deleted` to search both
live and soft-deleted records, or `--deleted-only` to match only soft-deleted
files and directories. With both flags, `--deleted-only` takes precedence.
The search descends through live directories to reach their deleted entries.
A deleted directory can itself match, but the search skips its contents because
the volume can reuse its storage.

For example, this finds soft-deleted files under `/Home` whose names end in
`.HC` with any ASCII capitalization and returns their paths and metadata.

```sh
paladinfs --image disk.img find '*.HC' --under /Home --deleted-only --type file --ignore-case --json
```

`find` prints one path per match, starting at the volume root. By default it
matches the entire name case-sensitively. `*` matches zero or more bytes and
`?` matches one byte.
With `--ignore-case`, literal ASCII letters match either case, including in
wildcard patterns. All other literal bytes match exactly. Results preserve the
stored names and paths.
Use a name pattern without `/` and quote wildcards so the shell passes them through.
The search skips structural directory links.

After `find`, the pattern and flags can appear in any order. Use `--json` for
a flat array of matches in depth-first disk order. Each match has the
`ls` fields plus `path`, the absolute display path, and `path_bytes`, the original
absolute path bytes as an array of integers, including the leading slash and
directory separators.
A search with no matches returns `[]` in JSON mode.

### Use raw path bytes

Put `--path-bytes` before the image subcommand to pass a JSON byte array as the
in-image path. This distinguishes names with different bytes even when they
have the same display text. A live entry and several deleted records can share
the same `path_bytes`. By default, `stat` returns the live entry's metadata,
and `cat` and `extract` read the live file's bytes. For deleted metadata,
`stat --deleted-only` selects the first matching tombstone in disk order.
The path option works with `stat`, `ls`, `tree`, `find --under`, `cat`,
`extract`, and in-image `compress` and `decompress`. Host paths and the
filename pattern use their usual syntax.

```sh
paladinfs --image disk.img --path-bytes stat '[47,255]' --json
paladinfs --image disk.img --path-bytes stat '[47,255]' --deleted-only --json
paladinfs --image disk.img --path-bytes extract '[47,255]' saved.bin --json
```

For a non-UTF-8 source path, the `cat` and `extract` JSON reports include
`source_path_bytes`. In-image conversions include `original_path_bytes` and
`resulting_path_bytes` when the corresponding paths contain non-UTF-8 bytes.

### Read a directory tree

`paladinfs --image disk.img tree [PATH] [--include-deleted] [--deleted-only] [--json]`
shows the hierarchy below a live directory. The path defaults to `/`, whose
on-disk name is `.`. With `--json`, the result is one directory object with
the same metadata fields. For a subtree such as `/Kernel/BlkDev`, the
top object's name is `BlkDev`. Flags can go before or after the path.

Each directory's `children` array lists its entries in disk order. By default,
the tree shows live entries. Add `--include-deleted` to include soft-deleted
records with bit `0x0100` set in `attr`. Traversal stops at each deleted
directory, which has `"children":[]`. Text output marks deleted entries with
`[deleted]`.

For example, `paladinfs --image disk.img tree /Home --deleted-only --json`
shows the soft-deleted entries below `/Home` and keeps only the live directories
needed to show their paths. If there are no deleted entries, the result is the
`Home` directory object with `"children":[]`. When both deletion flags are
present, `--deleted-only` takes precedence.

Empty live directories also have `"children":[]`. File objects have only the
metadata fields. In a full tree, if a live directory cluster has already been visited,
that entry has `"cycle":true` and `"children":[]`. The command reports the
repeated cluster on stderr and continues with the remaining entries.

### Stock ISO examples

```bash
# Build (run from project root)
cargo build --locked --release -p paladin-core

# List the volumes in the TempleOS ISO, then inspect its filesystem.
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso volumes
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso ls /Kernel --include-deleted --json
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso stat /Kernel/BlkDev/FileSysRedSea.HC.Z --json
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso find 'filesys*.hc.z' --under /Kernel --min-depth 2 --max-depth 2 --min-size 4096 --max-size 8192 --ignore-case --json
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso find '*' --under /Kernel/BlkDev --has-attr compressed --lacks-attr hidden --json
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso tree /Kernel --include-deleted --json
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso extract /StartOS.HC.Z StartOS.HC.Z

# Select the volume by its byte offset and read its boot fields and status as JSON.
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso --offset 0xB000 info --json
```

## Project layout

```text
./                          ← workspace root
├── README.md               ← this file
├── CONTRIBUTING.md         ← reporting issues and submitting changes
├── START-HERE.txt          ← quick start for the portable Windows ZIP
├── START-HERE-LINUX.txt    ← quick start for the Debian archive
├── LICENSE                 ← Unlicense full text
├── REDSEA-SPEC.md          ← on-disk format and archive codec
├── tools/                  ← release builds, documentation checks and QEMU tests
├── paladin-gui/            ← desktop app, panels, dialogs, and interaction tests
└── paladin-core/           ← Rust crate (library + CLI)
    ├── src/
    │   ├── lib.rs          ← crate root
    │   ├── boot.rs         ← boot sector / superblock parsing
    │   ├── fs.rs           ← mount, read, directory walk, path resolution
    │   ├── writer.rs       ← format, create, rename, move, delete, directory growth
    │   ├── writer/copy.rs  ← recursive directory copy
    │   ├── dir.rs attr.rs  ← directory entries and attribute flags
    │   ├── error.rs util.rs
    │   └── bin/paladinfs.rs ← CLI for image inspection and archive conversion
    └── tests/
        ├── copy_dir.rs     ← subtree copy, relocation, and rollback tests
        ├── oracle.rs       ← byte comparisons with an independent FAT32 extraction
        └── paladin_iso.rs  ← integration tests for the 2017 TempleOS ISO
```

## Building and testing

Use stable Rust with Cargo. The workspace uses the Rust 2024 edition. Both
Windows executables need a native linker and resource compiler. For the MSVC
toolchain, install the Visual Studio C++ build tools and Windows SDK. For
GNU, see the MinGW notes below. Python 3 is used by the release scripts.

Each Cargo source package includes the shared README, format specification
and license. The [root specification](REDSEA-SPEC.md) links to files in your
checkout. The two package copies link to the matching release tag on GitHub.
Native HolyC citations use the optional [reference files](#release-tests-with-templeos-fixtures).
After changing the specification, license or workspace version, run
`python tools/sync_package_docs.py` on Windows or
`python3 tools/sync_package_docs.py` on Debian before packaging.

Run the following commands from the full Paladin workspace. For Linux
prerequisites, see [Debian 13 source build](#debian-13-source-build).

```bash
cargo build --locked --workspace
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --doc
cargo update-archive-links --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo doc --locked --workspace --no-deps --document-private-items
cargo package --locked --workspace
```

Set `RUSTDOCFLAGS` to `-D warnings` for the strict documentation check. Cargo verifies both source archives locally during packaging.

### Release builds

Build on each target platform from the same workspace revision. Run the
appropriate script as the last build before packaging. Both scripts use
the locked release profile and remap local source, dependency and build
paths. The default output is `target/release`. An ordinary Cargo build can
put local paths back into the executables.

| Platform | Build both executables | Check an extracted archive without rebuilding |
| --- | --- | --- |
| Windows x64 | `python tools/build_windows_release.py` | `python tools/build_windows_release.py --check "path to extracted folder"` |
| Debian 13 amd64 | `python3 tools/build_linux_release.py` | `python3 tools/build_linux_release.py --check "path to extracted folder/bin"` |

The Windows check scans for absolute Windows paths. The Linux check looks
for build directories, home directories and Cargo cache paths in the ELF
files. Check the CLI with `paladinfs --version` and the GUI in the **Help**
menu. Keep the Windows ZIP, Debian tarball, shared source ZIP and matching
`.sha256` files in the Git-ignored `dist/` directory.

The workspace tests check all 32 links in the archive recognition table in
`REDSEA-SPEC.md`. From the full workspace, run `cargo update-archive-links --check` for a read-only
check. It exits with status 0 when all links are current. When any are stale,
it exits with status 1 and lists each affected cell, test name, current link,
and expected link on stderr.
Run `cargo update-archive-links` from the workspace to refresh stale link
destinations. It preserves the table labels, spacing, line endings, and
surrounding text. If all 32 links are current, it leaves the file untouched.

When rebuilding both packages under the same version number, give Cargo a fresh
target directory so the GUI verification uses the newly packaged core crate.
In PowerShell, run `cargo package --locked --workspace --target-dir "target/package-check-$(New-Guid)"`.

On Windows with the GNU Rust toolchain, if the linker reports
`cannot find -lshlwapi`, point `LIBRARY_PATH` at the x64 MinGW import
libraries. The GNU linker can also use the system DLL directly.
To try this in PowerShell, set the following variable
before running Cargo in the same session.

```powershell
$env:LIBRARY_PATH = "$env:SystemRoot\System32;$env:LIBRARY_PATH".TrimEnd(';')
```

If a clean GNU build reports a missing `dlltool.exe` or a `CreateProcess`
error from dlltool, put the x64 MinGW binutils directory containing both
`dlltool.exe` and `as.exe` on `PATH` for that build. Both Windows GNU
executables also use `windres.exe` from binutils to embed their version
in Windows file properties.

### Debian 13 source build

Use the Paladin 1.1.0 source tree on Debian 13 (trixie) amd64. Install
the build tools and rustup, then run Cargo as your regular user from the
workspace root. If you already use rustup, omit it from the package list.
`libarchive-tools` supplies `bsdtar` for an independent ISO extraction test.

```sh
sudo apt update
sudo apt install build-essential ca-certificates libarchive-tools python3 rustup
rustup show active-toolchain
cargo build --locked --release --workspace --bins
./target/release/paladinfs --help
```

To install both programs, the desktop launcher and the shield icon under
`/usr/local`, run the following from the workspace root after building.

```sh
sudo sh tools/install-linux.sh
```

Start **Paladin** from the application menu or run `paladin` in an X11 or
Wayland desktop session with OpenGL support. You can also run
`./target/release/paladin` directly. Without the installed desktop entry
and icon, Wayland desktops may show a generic icon.

For file pickers, use `xdg-desktop-portal` with a backend
for your desktop, such as `xdg-desktop-portal-gtk`, and `zenity` for fallback
dialogs. On X11 and native Wayland, drag local files and folders from a file
manager onto a writable volume to copy them. Wayland requires a compositor
that supports copy actions and a source that offers local file URIs
(`text/uri-list`). For other sources, open the destination and choose
**File → Import files…** or **Import folder…**. Dragging an entry within
the image moves it on both desktops.

For **File → Boot in QEMU…**, install the optional Debian packages
`qemu-system-x86` and `qemu-system-gui`.

To test the library and CLI without a desktop, run
`cargo test --locked -p paladin-core --all-targets`. The full workspace
tests also run headlessly and use simulated GUI input.

### Release tests with TempleOS fixtures

The oracle tests read the stock 2017-11-20 image and compare file contents with
an independent FAT32 extraction made using TempleOS's installer. Put the ISO
at the workspace root as `Tos_distro_2017.11.20_19-52.iso` and the extracted
tree in `src-terry/`, or set `PALADIN_ISO` and `PALADIN_SRC_TERRY` to their
locations. The complete reference tree includes both the original `.Z`
archives and their expanded files. Git ignores the default fixture locations.

Set `PALADIN_REQUIRE_ORACLES=1` for a release run. Missing fixtures fail the
tests in this mode. Ordinary development runs can skip missing fixtures.
In PowerShell, set the variable for the current session.

```powershell
$env:PALADIN_REQUIRE_ORACLES = '1'
cargo test --locked --workspace --all-targets
```

In a Linux shell, set it for the test command.

```sh
PALADIN_REQUIRE_ORACLES=1 cargo test --locked --workspace --all-targets
```

To read the RedSea driver's HolyC source directly on the host, run this from
the workspace root with the stock ISO there and the release CLI built.
The command writes `FileSysRedSea.HC` in the current directory. Supply a
different host output path to save it elsewhere.

```sh
./target/release/paladinfs --image Tos_distro_2017.11.20_19-52.iso extract /Kernel/BlkDev/FileSysRedSea.HC.Z FileSysRedSea.HC --decompress
```

To check writes against the native filesystem driver, run the guest round trip
with Python 3, a built CLI, and QEMU's x86-64 emulator. Supply `--qemu` if the
emulator is outside your PATH.

```powershell
python tools/templeos_roundtrip.py Tos_distro_2017.11.20_19-52.iso --paladinfs ./target/release/paladinfs.exe
```

On Linux, use the executable without the `.exe` suffix.

```sh
python3 tools/templeos_roundtrip.py Tos_distro_2017.11.20_19-52.iso --paladinfs ./target/release/paladinfs
```

The check boots the stock ISO read-only and attaches a disposable writable IDE
disk. TempleOS reads a file created by Paladin and rewrites it. After QEMU
exits, Paladin checks the resulting bytes and verifies the volume.

### Create a scratch image

`cargo run --locked -p paladin-core --example scratch_volume -- scratch.img`
creates a 512 KiB raw RedSea volume. Supply a sector count after the filename
to change its size. To replace an existing file, pass `--replace` after Cargo's
`--` separator. The formatter stages the new image and publishes it after a
successful format.

### ISO regression smoke test

With the 2017-11-20 ISO at the workspace root, the following command prints
709 lines, including the root directory.

```bash
./target/debug/paladinfs --image Tos_distro_2017.11.20_19-52.iso tree /
```

### Design choices

Newly formatted roots contain `.` and a self-pointing `..`, matching the layout
TempleOS expects. Whenever an operation appends a directory entry, Paladin
leaves a zero-name record after it and grows the directory when necessary.
A one-sector directory has room for five ordinary entries
alongside its two structural entries and its end marker.

Older Paladin images may have an ordinary child in root slot 1. Paladin preserves
that child, including during root relocation. Mounting an older image leaves its
layout intact. To migrate the live contents to a native root layout, export
each live top-level folder to the host and import it into a freshly formatted
volume. Save any loose root files as stored bytes and add them to the new root.
In-image Copy/Paste works within a single mounted volume. A host round trip
creates new records with unset timestamps and newly assigned attributes.
Deleted records stay on the source image. Keep the original if you need its
metadata or deletion history.

## Scope

Paladin edits disk images on the host. To run TempleOS itself, use a virtual
machine such as QEMU with a bootable TempleOS ISO. Paladin does not include
an emulator, a HolyC compiler or an operating system.

## Feedback and contributions

[Report a bug or suggest a feature](https://github.com/fullread/Paladin/issues/new/choose).
Include the steps to reproduce a problem and keep private disk images out of
public reports. See [Contributing](https://github.com/fullread/Paladin/blob/main/CONTRIBUTING.md) for the development workflow.
The automated checks run on [Windows](https://github.com/fullread/Paladin/actions/workflows/windows.yml)
and [Debian](https://github.com/fullread/Paladin/actions/workflows/debian.yml).

## License and credits

Paladin is dedicated to the public domain under the [Unlicense](LICENSE).
The `licenses` folder in each binary distribution contains its third-party notices.

The RedSea filesystem was designed by Terry A. Davis (December 15, 1969 – August 11, 2018) as part of TempleOS. Rest in peace.

Terry released TempleOS into the public domain. Paladin continues in that spirit.

Paladin by [@fullread](https://github.com/fullread)
