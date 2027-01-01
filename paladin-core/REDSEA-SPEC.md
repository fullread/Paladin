# RedSea Filesystem — Specification

This specification covers the RedSea format in TempleOS 5.03 (2017-11-20) and the reader and writer in Paladin 1.1.0.

The native layouts and constants come from Terry A. Davis's HolyC kernel headers and RedSea driver, extracted from the TempleOS installer's FAT32 partition. References to Paladin describe the implementation in this workspace.

An independent reader or writer can use the field layouts, sector addressing, directory conventions and archive algorithms below. Where TempleOS and Paladin interpret the same record differently, the corresponding section describes each implementation.

## Source citations

The root specification links to Paladin source files in the same checkout. The copies in the Cargo packages link to the corresponding release tag on GitHub.

The table lists selected TempleOS files. Native citations give the path relative to the optional `src-terry/` tree and the line number in the expanded file. The workspace README explains how to obtain the fixtures. [Fixture setup](https://github.com/fullread/Paladin/blob/v1.1.0/README.md#release-tests-with-templeos-fixtures)

| File | Role |
|---|---|
| `Kernel/KernelA.HH` | Struct definitions, constants |
| `Kernel/BlkDev/FileSysRedSea.HC` | Reference implementation (read, write, format) |
| `Kernel/BlkDev/DskClus.HC` | Cluster/block conversion (proves cluster = sector for RedSea) |
| `Kernel/BlkDev/DskDrv.HC` | Selection of the bitmap sector for a RedSea cluster |
| `Kernel/BlkDev/DskFmt.HC` | Format and partition-type setup |
| `Kernel/BlkDev/DskAddDev.HC` | ATA partition scan and filesystem selection |
| `Kernel/BlkDev/DskCDDVD.HC` | Optical volume detection and native RedSea publisher marker |
| `Kernel/BlkDev/DskStrA.HC` and `Kernel/StrA.HC` | Filename rules, search masks and archive suffix recognition |
| `Kernel/BlkDev/DskFile.HC` | Whole-file reads and writes, resident cache and compression |
| `Kernel/KDate.HC` | Calendar and time conversion |
| `Kernel/Compress.HC` | Native archive encoder and decoder |
| `Adam/ABlkDev/DskChk.HC` | Native bitmap checking and repair |
| `Adam/Opt/Boot/BootHDIns.HC` | Hard-disk loader installation in the partition boot record |
| `Adam/Opt/Boot/DskISORedSea.HC` | Native TempleOS disc descriptors, boot catalog and kernel location in the bootloader |
| `Doc/RedSea.DD` | Terry's own design notes |
| `Doc/BlkChain.DD` | Design rationale for contiguous-only files |
| `Doc/Reliability.DD` | Design rationale for omitting bad-block tables, redundant FATs |


## 1. Overview

RedSea is a 64-bit, single-volume, contiguous-file filesystem designed by Terry A. Davis for TempleOS. Davis described whole-file operations and limited file growth as deliberate choices to keep TempleOS simple and preserve its character as a toy operating system. Design rationale (`Doc/BlkChain.DD:5`)

**Key properties:**

- **Sector size**: 512 bytes (`BLK_SIZE`). This is fixed; not configurable.
- **Cluster = sector.** A stored cluster number counts 512-byte sectors from the start of the original medium. Section 3 translates that number to a byte offset in the image being read.
- **File data is contiguous.** A nonempty regular file occupies `ceil(size / 512)` consecutive sectors starting at `clus`. An empty file can own zero or one sector (§8).
- **File growth.** A longer replacement can reuse the original sectors if its contents still occupy one contiguous run. See [File replacement and sector reuse](#file-replacement-and-sector-reuse).
- **Free space is tracked by an allocation bitmap.** Each data sector has one bit. Bit zero reserves the last bitmap sector (§5).
- **Directories are themselves files** containing a contiguous array of fixed-size 64-byte entries (`CDirEntry`).
- **Allocation and recovery.** RedSea has one allocation bitmap. There is no backup allocation table, bad-block table or journal. Directory capacity and starting cluster appear in both the self-record and the enclosing directory entry (§6). Mounting depends on a readable boot record with valid signatures and volume geometry (§4).
- **Sector addresses and sizes.** RedSea stores sector counts, sizes and cluster numbers as signed 64-bit integers.

### File replacement and sector reuse

**TempleOS.** `RedSeaFileWrite` receives the complete replacement buffer. It first passes the filename as a search mask to `RedSeaFilesDel`, which marks matching regular files deleted and releases their sectors. For a nonempty replacement, the writer then allocates one contiguous run, writes the supplied bytes, and publishes the new directory entry. The allocator can reuse sectors released by the deletion scan. Native write order (`Kernel/BlkDev/FileSysRedSea.HC:521`)

Two valid names illustrate when the old extent stays allocated during that search for space. The deletion scan skips entries beginning with a period, such as `.profile`. A mask beginning with `!`, such as `!Notes.HC`, is an exclusion with no positive match. In both cases `RedSeaDirNew` releases the old extent when it finds the exact live name during publication. On a full volume a nonempty replacement can therefore fail at the preceding allocation step. Deletion scan (`Kernel/BlkDev/FileSysRedSea.HC:480`) · Exclusion masks (`Kernel/BlkDev/DskStrA.HC:63`) · Exact-name publication (`Kernel/BlkDev/FileSysRedSea.HC:424`)

**Paladin.** In-image compression and decompression update the file’s existing directory slot (§10.2). The result needs `max(1, ceil(result_size_in_bytes / 512))` sectors. If it fits in the source allocation, Paladin keeps the starting cluster and releases any unused trailing sectors. If it needs more sectors, Paladin marks the source extent available in a working copy of the bitmap and chooses the first sufficiently long contiguous run. That run can combine source sectors with adjacent free space or lie elsewhere. Before committing, Paladin checks both extents for overlap with other live files or directories. If no run fits, the original file remains intact. [Conversion allocator](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/convert.rs#L173) · [Ownership check](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/ownership.rs#L163)

For example, on the full stock ISO, `PersonalNotes.DD.Z` expands within its original one-sector allocation. `StartOS.HC.Z` occupies two sectors and needs three when expanded, so Paladin leaves it in its compressed form. [Stock ISO regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/oracle.rs#L190)

## 2. Numeric conventions

- **Endianness.** Multi-byte values in RedSea structures are little-endian. The enclosing ISO 9660 descriptors use paired byte orders for certain fields (§3).
- **All multi-byte integers are signed I64 unless otherwise noted.** Unsigned types (`U8`, `U16`, `U32`, `U64`) are used only where specifically noted in the struct layouts below.
- **Packing**: all on-disk structures are packed (no padding between fields). This matches HolyC's default and corresponds to `#pragma pack(1)` in C.


## 3. Volume layout

A RedSea volume occupies consecutive 512-byte sectors. The boot record's `drv_offset` is the sector number where the volume began on the original medium. The mount offset, `volume_byte_offset`, is the byte position of that boot record in the current image. Extracting a volume byte for byte makes its mount offset zero and preserves every stored sector number.

Read the boot record at `volume_byte_offset`. For any stored sector number `S` within the volume, its byte position in the current image is

```text
byte_offset(S) = volume_byte_offset + (S - drv_offset) * 512
```

Compute offsets with checked arithmetic. For a read of one or more sectors, check that the entire sector range lies within the volume and that the image supplies the requested bytes.

```
Sector on original medium      Contents
───────────────────────────    ─────────────────────────────────────────
drv_offset                     CRedSeaBoot (boot sector / superblock)
drv_offset + 1                 First sector of allocation bitmap
...                            Bitmap continues for `bitmap_sects` sectors
drv_offset + 1 + bitmap_sects  First data sector (data_area)
...                            Data sectors (directories and files)
drv_offset + sects - 1         Last sector of volume
```

Paladin's `data_area = drv_offset + 1 + bitmap_sects` is the first sector available for file or directory data. The exclusive upper bound is `volume_end = drv_offset + sects`. Paladin translates these stored sector numbers to image byte positions with the formula above. [Paladin address translation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L223)

TempleOS reads the boot record at the device's configured sector `dv->drv_offset`. It sets the first bitmap sector to `dv->drv_offset + 1` and the bitmap origin `dv->data_area` to `dv->drv_offset + br.bitmap_sects`, the final bitmap sector. The driver uses `br.root_clus` and other stored clusters directly as device sector numbers. A native mount therefore requires the original sector coordinates or an image whose stored addresses have been adjusted for the new location. Section 11 shows what happens after extraction. Native initialization (`Kernel/BlkDev/FileSysRedSea.HC:64`) · Cluster mapping (`Kernel/BlkDev/DskClus.HC:31`) · File-backed device (`Kernel/BlkDev/DskBlk.HC:50`)

### RedSea on optical media

The stock TempleOS 5.03 disc uses 2048-byte optical blocks. The RedSea volume starts at optical block 22, byte offset `0xB000`, with a RedSea `drv_offset` of 88. The primary, boot, supplementary and terminating descriptors occupy blocks 16–19. TempleOS recognizes the NUL-terminated string `TempleOS RedSea` at byte 314 of its supplementary descriptor and uses that descriptor’s volume space size to set the device’s read limit. Paladin verifies that each descriptor covers the entire RedSea volume and fits within the physical ISO file. The two lengths may differ when both satisfy these bounds. Section 4 describes how the BIOS boots the disc. Native mount (`Kernel/BlkDev/DskCDDVD.HC:29`)

In each primary and supplementary descriptor, bytes 80–83 hold the volume space size in optical blocks as a little-endian `U32`, and bytes 84–87 hold the same value in big-endian order. Bytes 128–129 and 130–131 encode the logical block size as little- and big-endian `U16` values respectively. On the stock ISO each descriptor declares 8,470 blocks and encodes 2,048 bytes per block as `00 08 08 00`. Paladin checks both byte orders when verifying a native bootable disc. [Descriptor validation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/iso/bootable.rs#L37)

When enlarging a native bootable disc, Paladin updates the RedSea sector count and both copies of the disc length in each optical descriptor. If the allocation bitmap needs additional sectors, the data area moves by the same number of sectors, so each existing allocation bit still describes the same data. Paladin adjusts directory cluster fields, the root location in the boot sector and native descriptors, and the loader’s kernel block, block count and 512-byte offset within the first optical block. Previously unused bitmap padding becomes free storage.

Paladin's blank data ISO uses the same volume offset and supplementary marker. Its type-0 descriptor has a private system identifier and the disc contains no bootloader. An ISO 9660 root directory entry named `REDSEA.IMG;1` covers the entire RedSea volume in place. The ISO root directory and its two path tables follow the volume, outside the RedSea allocator's range. Extracting that entry yields a raw image that Paladin can mount at byte zero with its recorded `drv_offset` of 88.

## 4. Boot sector / superblock (`CRedSeaBoot`)

Exactly one sector (512 bytes), at byte `volume_byte_offset` in the current image. Field offsets in the table are bytes from the beginning of this record.

| Offset | Size | Type | Field | Meaning |
|---:|---:|---|---|---|
| 0 | 3 | `U8[3]` | `jump_and_nop` | Optional x86 jump and NOP installed for partition boot |
| 3 | 1 | `U8` | `signature` | RedSea filesystem signature, always `0x88` (`MBR_PT_REDSEA`) |
| 4 | 4 | `U8[4]` | `reserved` | Zero |
| 8 | 8 | `I64` | `drv_offset` | Sector number of this boot record on the original medium |
| 16 | 8 | `I64` | `sects` | Total sectors in the volume |
| 24 | 8 | `I64` | `root_clus` | Sector number of the root directory's first sector |
| 32 | 8 | `I64` | `bitmap_sects` | Number of sectors used by the allocation bitmap |
| 40 | 8 | `I64` | `unique_id` | Opaque identifier supplied by the formatter. TempleOS uses `GetTSC ^ Now`. Paladin XORs the two 64-bit halves of a host-clock reading in nanoseconds since the Unix epoch. Equal readings can yield equal IDs. TempleOS formatter (`Kernel/BlkDev/FileSysRedSea.HC:112`) · [Paladin formatter](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L457) |
| 48 | 462 | `U8[462]` | `code` | Space for an optional partition boot loader |
| 510 | 2 | `U16` | `signature2` | Required trailing word `0xAA55`, stored as bytes `55 AA` |

Both `RedSeaInit` and `RedSeaValidate` require `0x88` at byte 3 and `55 AA` at bytes 510–511 of the volume boot record. Mounting at an explicit byte offset in Paladin reads the boot sector and checks its signatures and declared geometry, including bitmap capacity and root cluster bounds. The parser skips the jump, reserved and loader bytes. Native signature checks (`Kernel/BlkDev/FileSysRedSea.HC:65`) · [Paladin boot parser](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/boot.rs#L105)

Automatic discovery additionally requires the declared volume to fit the backing image. It reads the first root sector and requires a live directory self-entry named `.` with the declared root cluster and a nonnegative size whose rounded sector count fits. A zero or partial-sector size can pass this probe. Use `paladinfs verify` to inspect the reachable directory tree and its bitmap allocations. [Discovery probe](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs/detect.rs#L56)

### MBR partition types on ATA disks

The MBR partition entry has its own type byte. TempleOS uses these two values for RedSea volumes on partitioned ATA disks.

| MBR type | When TempleOS writes it | How the ATA partition scanner handles it |
|---|---|---|
| `0x0B` (`MBR_PT_FAT32a`) | The normal `RedSeaFmt` path calls `DrvTypeSet(drv_let, FSt_FAT32)` to give the partition a FAT32 label for BIOS compatibility. It writes RedSea structures into the volume. | Reads the partition’s first sector. If byte 3 is `0x88`, calls `RedSeaInit`, which checks both signatures. Otherwise it calls `FAT32Init`. |
| `0x88` (`MBR_PT_REDSEA`) | Calling `DrvTypeSet(drv_let, FSt_REDSEA)` explicitly labels the existing partition as RedSea. | Calls `RedSeaInit` directly. The volume must still carry both signatures. |

The scanner applies the same byte-3 probe to the other FAT32 type aliases it recognizes. Native formatter (`Kernel/BlkDev/FileSysRedSea.HC:104`) · Partition type writer (`Kernel/BlkDev/DskFmt.HC:23`) · Partition scanner (`Kernel/BlkDev/DskAddDev.HC:96`) · TempleOS design notes (`Doc/RedSea.DD:21`)

### Why the stock ISO has zeroed loader fields

`RedSeaFmt` starts with a zero-filled boot record and writes the filesystem fields. For a hard-disk installation, `BootHDIns` can subsequently write the jump and loader into that partition boot record. Native formatter (`Kernel/BlkDev/FileSysRedSea.HC:98`) · Hard-disk boot installation (`Adam/Opt/Boot/BootHDIns.HC:37`)

On the stock ISO the BIOS follows the El Torito boot descriptor at optical block 17 to the catalog at block 20. The catalog’s `0x88` boot indicator marks its no-emulation entry as bootable. That entry directs the BIOS to load and execute the first-stage loader at block 21, which in turn loads `/0000Boot/0000Kernel.BIN.C` using the kernel’s recorded location. The RedSea boot record at block 22 supplies filesystem metadata, so its three jump bytes (0–2) and all 462 loader bytes (48–509) are zero. Native catalog (`Adam/Opt/Boot/DskISORedSea.HC:90`) · First-stage loader setup (`Adam/Opt/Boot/DskISORedSea.HC:28`)


## 5. Allocation bitmap

The bitmap begins at sector `drv_offset + 1` and occupies `bitmap_sects` consecutive sectors. Each 512-byte bitmap sector contains 4096 bits. TempleOS and Paladin formatters set `bitmap_sects = ceil(sects / 4096)`. In the HolyC sizing expression, `BLK_SIZE<<3` denotes this 4096-bit capacity in both the numerator and the denominator.

**Mapping a sector to a bit.** In stored sector coordinates, `bitmap_base = drv_offset + bitmap_sects` is the last sector occupied by the bitmap. On the original device, `dv->drv_offset` matches the stored `drv_offset`, so `dv->data_area` equals `bitmap_base`. For a sector `S` in the range `bitmap_base <= S < volume_end`, the native `DrvFATBlkSet` selects the bitmap sector and `RedSeaFreeLstBuild` tests the bit within it.

```text
i              = S - bitmap_base                 # bit index in the entire bitmap
bitmap_sector  = drv_offset + 1 + floor(i / 4096)
bit_in_sector  = i % 4096
byte_in_sector = floor(bit_in_sector / 8)
mask           = 1 << (bit_in_sector % 8)
```

Read the byte at `byte_offset(bitmap_sector) + byte_in_sector` using §3. A set bit means allocated. For a buffer containing the entire bitmap, the equivalent test is `(bitmap[floor(i / 8)] & mask) != 0`. Bits are numbered least significant first within each byte. At the sector boundary, global bit 4095 is the final bit of the first bitmap sector and global bit 4096 is the first bit of the second.

Bit zero represents the last bitmap sector itself and must be set. The boot sector and any earlier bitmap sectors are reserved metadata outside the represented range. Bit one represents the first data sector. To measure free space, count clear bits with indices `1 <= i < volume_end - bitmap_base`. Indices at or beyond that upper bound are padding.

**Fresh volumes.** Paladin allocates a one-sector root at the first data sector. Bitmap bits zero and one are set, so the first bitmap byte is `0x03` and the remaining bitmap bytes are zero. TempleOS reserves bit zero and then allocates the configured initial root size, with a minimum of one sector. With a three-sector initial root, the first bitmap byte is `0x0F`. After directory growth or relocation, use the current `root_clus` from the boot record to locate the root.

## 6. Directory entries (`CDirEntry`)

Each on-disk directory entry is exactly 64 bytes (`CDIR_SIZE`). A directory is a contiguous run of sectors holding an array of these entries.

| Offset | Size | Type | Field | Meaning |
|---:|---:|---|---|---|
| 0 | 2 | `U16` | `attr` | Bitfield, see §6.1 |
| 2 | 38 | `U8[38]` | `name` | Null-terminated filename, up to 37 name bytes plus the terminator (`CDIR_FILENAME_LEN = 38`). See §6.4. |
| 40 | 8 | `I64` | `clus` | First sector of the extent on the original medium, or an unallocated empty-file sentinel (§8) |
| 48 | 8 | `I64` | `size` | File length in bytes. A native directory's self-entry and its entry in the parent both store its allocated byte capacity (§9). The structural `..` record has size zero. |
| 56 | 8 | `CDate` | `datetime` | Modification timestamp (see §7) |

**Total: 64 bytes.**

The HolyC `CDirEntry` class declares additional fields (`next`, `parent`, `sub`, `full_name`, `user_data`, `user_data2`) **before** the `start` marker; those are runtime-only and never written to disk. The on-disk image starts at the `start` marker, hence `CDIR_SIZE = sizeof(CDirEntry) - offset(CDirEntry.start) = 64`.


### 6.1 Attribute flags (`RS_ATTR_*`)

The `attr` field is a 16-bit bitfield. The "FAT-style" low byte (compatible with DOS attributes) plus RedSea-specific flags in the high byte:

| Bit | Hex | Symbol | Meaning |
|---:|---:|---|---|
| 0 | 0x0001 | `READ_ONLY` | Stored DOS-style read-only flag, displayed as `R` |
| 1 | 0x0002 | `HIDDEN` | DOS hidden |
| 2 | 0x0004 | `SYSTEM` | DOS system |
| 3 | 0x0008 | `VOL_ID` | DOS volume label entry |
| 4 | 0x0010 | `DIR` | Entry is a subdirectory |
| 5 | 0x0020 | `ARCHIVE` | DOS archive |
| 8 | 0x0100 | `DELETED` | Soft-delete marker (see below) |
| 9 | 0x0200 | `RESIDENT` | TempleOS caches the stored bytes in Adam’s file cache on read or write. See §10 for subsequent reads. |
| 10 | 0x0400 | `COMPRESSED` | Stored archive marker. See §10 for filename recognition and payload format. |
| 11 | 0x0800 | `CONTIGUOUS` | Always set on RedSea (files are always contiguous) |
| 12 | 0x1000 | `FIXED` | Kernel-defined flag. Fixed-position files appear as a proposal in the native notes. Kernel definition (`Kernel/KernelA.HH:2510`) · Design note (`Demo/AcctExample/PersonalNotes.DD:304`) |

Use `paladinfs --image disk.img find '*' --has-attr read-only` to list entries with `READ_ONLY` set. A writable mount permits renaming and deleting a file with this bit set. TempleOS `RedSeaFilesDel` also permits deletion regardless of this bit. To disable image edits for every entry in a GUI session, select **Open read-only** when mounting. Native deletion (`Kernel/BlkDev/FileSysRedSea.HC:480`) · [Paladin deletion](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L938) · [GUI mount mode](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/panels/listing.rs#L396)

The kernel also defines `RS_ATTR_LONG_NAME = READ_ONLY | HIDDEN | SYSTEM | VOL_ID = 0x000F` for FAT-style long-filename entries. RedSea uses the name field in each 64-byte record.

### 6.2 Soft delete

**What TempleOS preserves.** `RedSeaFilesDel` sets the `DELETED` bit (`0x0100`) in the matched file or directory record and writes the directory sector. Every other bit in that 64-byte record survives, including the other attributes, the name bytes, the starting cluster (`clus`), the stored `size`, and all eight modification-time bytes (`datetime`). Live lookup skips the deleted record and continues scanning. A zero first name byte marks the end of the directory (§9). Native deletion (`Kernel/BlkDev/FileSysRedSea.HC:486`) · Native lookup (`Kernel/BlkDev/FileSysRedSea.HC:185`)

**When storage can be reused.** After writing the record, TempleOS releases `ceil(size / 512)` sectors beginning at `clus`. An empty file releases zero sectors. The bitmap bits are cleared without erasing the data, so the next allocation can overwrite those sectors while the deleted record still points to them. Independently, `RedSeaDirNew` can overwrite the entire deleted slot with a new entry, even one with a different name. A surviving record identifies the former extent but cannot establish which bytes remain there. Bitmap release (`Kernel/BlkDev/FileSysRedSea.HC:280`) · Allocation (`Kernel/BlkDev/FileSysRedSea.HC:312`) · Slot reuse (`Kernel/BlkDev/FileSysRedSea.HC:417`)

**Paladin's writer.** Paladin's file and directory deletion operations set the same flag and leave the data and its bitmap allocation in place. Deleting an entry in Paladin therefore does not increase free space. Paladin appends new entries, so a live entry can share a name with an older deleted record. [File deletion](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L938) · [Directory deletion](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/remove.rs#L130) · [Name reuse test](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L4358)

**Inspecting a surviving record.** In the GUI, **View → Show deleted** reveals deleted entries in live directories. Selecting one shows its kind, name and name bytes, attributes, recorded cluster, stored size, readable modification time when set, and raw timestamp bytes. Deleted directories appear as leaves. File-content preview and export require a live file. [GUI inspector](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/panels/preview.rs#L572)

The CLI commands `ls`, `stat`, `find`, and `tree` accept `--include-deleted` and `--deleted-only` with `--json`. Each entry's `name_bytes` array preserves the exact bytes of its name. Only `find` also returns the absolute `path_bytes`. With `stat`, keep the requested path. For `ls`, append each name to the requested directory. For `tree`, start at the requested directory and append each child's `name_bytes` as you descend, separating components with `/` (byte 47). [Entry fields](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1308) · [Find results](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1353) · [Tree children](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1552)

Several records can share the same path bytes. Passing a deleted result's path to `cat` or `extract` can read a live replacement. To inspect deleted metadata, `paladinfs --image disk.img stat /Notes.HC --deleted-only --json` selects the first deleted record of that name in disk order, even if the path has been reused. The same selection rules apply with `--path-bytes`. [Path lookup](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L1060) · [CLI content lookup](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L976) · [Reused-name regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/cli_offsets.rs#L1452)

### 6.3 The self-entry and the parent-pointer entry

**Slot zero is the directory's self-entry.** Its `size` field gives the allocated capacity of the directory body in bytes, including the structural records, children, end marker and unused space. Readers take this size from the first sector of the directory itself.

- **Root directory.** `RedSeaFmt` writes `.` in slot zero (byte `0x2E` followed by NUL). Slot one holds `..` and points back to the root.
- **Subdirectories.** `RedSeaMkDir` writes the directory's own name in slot 0 and the parent's current cluster in slot 1 (`..`). If TempleOS later relocates the parent, it updates the incoming directory entry or the boot sector's root pointer. Its children can retain the old cluster in their on-disk `..` records. During enumeration, `RedSeaFilesFind` fills in the current parent cluster from the directory path. Native growth (`Kernel/BlkDev/FileSysRedSea.HC:381`) · Native enumeration (`Kernel/BlkDev/FileSysRedSea.HC:560`)

When deleting a child, TempleOS first puts `.` followed by NUL in slot zero of its working buffer. If it deletes a child in the first directory sector, writing that sector also persists the new self-entry name. Thus `/Home/QA` can have `QA` or `.` in its own slot zero while its entry in `/Home` still says `QA`. Readers locate the self-entry by position. Initial self-entry (`Kernel/BlkDev/FileSysRedSea.HC:614`) · Deletion buffer (`Kernel/BlkDev/FileSysRedSea.HC:474`) · Directory-sector write (`Kernel/BlkDev/FileSysRedSea.HC:487`)

**Paladin writer compatibility.** In a newly formatted root, slot 0 is `.` and slot 1 is `..`. Both records carry `DIR | CONTIGUOUS` and the root's absolute cluster. The self-entry records the directory size and the parent record has size zero. Paladin leaves their timestamps unset. Older Paladin roots can hold an ordinary child in slot 1. Paladin preserves that record when reading, appending or relocating the root. TempleOS's `RedSeaFilesFind` overwrites the cluster in slot 1 of its enumeration buffer, so native tools can report the wrong cluster for that child on a legacy image.

**End marker.** The first unused record has a zero first name byte and lies inside the size recorded in slot 0. Paladin reserves a full 64-byte record for it. Five ordinary entries fit in a 512-byte directory with two structural records. Appending the sixth grows the directory and places the marker at the start of the second sector. An append to a legacy directory already packed to its end grows it first. Opening such a directory for inspection leaves it untouched.

### 6.4 Filename validity

An ordinary filename is 1–37 bytes followed by a zero terminator. TempleOS 5.03 checks each name byte against `char_bmp_filename`. The first eight 32-bit words cover all 256 possible byte values. Byte `b` is allowed when bit `b % 32` in word `b / 32` is set, counting from the least significant bit. Native validator (`Kernel/BlkDev/DskStrA.HC:249`) · Kernel bitmap (`Kernel/StrA.HC:345`)

```c
U32 char_bmp_filename[16] = {
    0x00000000, 0x03FF73FB, 0xEFFFFFFF, 0x6FFFFFFF,
    0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF,
    0, 0, 0, 0, 0, 0, 0, 0
};
```

- Printable ASCII bytes (`0x20–0x7E`) are valid except `"`, `*`, `+`, `/`, `:`, `;`, `<`, `=`, `>`, `?`, `\`, and `|`. For example, `A+B.HC` fails native lookup and `~` is a valid name.
- Bytes `0x80–0xFF` are all valid and each counts as one byte toward the length limit. Control bytes `0x00–0x1F` and `0x7F` are invalid within a name.

Paladin applies the native byte rules to newly written names. It reads existing entries using the stored bytes, so a name such as `A+B.HC` in an older image can still be listed, inspected, or renamed to a valid name.

**Spaces in paths.** ASCII space (`0x20`) is legal on disk. Paladin distinguishes `Notes` from `Notes\x20`, where `\x20` denotes one trailing space. TempleOS `FileRead` and `FileWrite` trim whitespace from the ends of the supplied path before looking up the name. If both records exist, passing `/Home/Notes\x20` can therefore read or replace `/Home/Notes`. An interior space in `My Notes` survives. Native read (`Kernel/BlkDev/DskFile.HC:8`) · Native write (`Kernel/BlkDev/DskFile.HC:84`) · Path handling (`Kernel/BlkDev/DskStrA.HC:175`) · Directory context (`Kernel/BlkDev/DskDirContext.HC:32`) · Whitespace removal (`Kernel/StrA.HC:541`)

The names `.` and `..` are reserved for structural records. Paladin also rejects destination directory names beginning with a period. TempleOS skips leading-dot directories during recursive enumeration, and its disk checker can free their storage during repair. Existing directories such as `.config` remain inspectable, and ordinary files such as `.profile` can be created. Native enumeration (`Kernel/BlkDev/FileSysRedSea.HC:569`) · Disk repair (`Adam/ABlkDev/DskChk.HC:87`)

## 7. CDate timestamp

8 bytes, packed:

| Offset | Size | Type | Field |
|---:|---:|---|---|
| 0 | 4 | `U32` | `time`, elapsed fraction of a day in units of 2⁻³² days |
| 4 | 4 | `I32` | `date`, signed days since 0000-01-01 |

Both fields are little-endian. In `Kernel/KDate.HC`, the day number for
January 1 of year `y` is `365*y + n/4 - n/100 + n/400 - n/4000`, where
`n = y - 1` and integer division truncates toward zero. Year zero has
365 days. The record contains no time zone.

To display whole seconds as TempleOS does for timestamps it writes,
convert the unsigned fraction to ten-thousandths of a second with
`((time * 864000000) >> 32) + 1`, using a 64-bit product. The extra unit
compensates for truncation in TempleOS's `Struct2Date`. Paladin divides
by 10000 and caps the result at 86399 to keep the last ticks within the
recorded day. For example, `65 7c e8 e1 5c 3e 0b 00` decodes to
`2017-06-16 21:10:44`.

Eight zero bytes represent midnight on 0000-01-01 in the calendar. For a directory entry, Paladin treats these bytes as an unset modification time. Its JSON metadata preserves all eight bytes in `datetime` and returns `null` in `datetime_readable`. [CLI timestamp conversion](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1303)

## 8. Reading a file

For a live regular file, `size` is the length of its stored contents in bytes. Reject a negative size. If `size == 0`, return an empty byte sequence without seeking to `clus` or reading a data sector.

For `size > 0`, compute `n = ceil(size / 512)`. The entire range `[clus, clus + n)` must lie within `[data_area, volume_end)`. Read from `byte_offset(clus)` (§3) and return exactly `size` bytes. A sector-based reader can read all `n` contiguous sectors in one operation and discard any final padding. For a compressed file these are the stored archive bytes (§10).

**Allocation accounting for a live empty file.** Use both the size and the cluster field when checking ownership or interpreting the bitmap.

| Record with `size == 0` | Sectors Paladin expects | How the record is created |
|---|---:|---|
| `clus == -1` | 0 | When the TempleOS whole-file writer `RedSeaFileWrite` receives zero stored bytes, it skips data allocation and sets the entry’s cluster to `INVALID_CLUS` (−1). Native whole-file writer (`Kernel/BlkDev/FileSysRedSea.HC:522`) |
| `clus == 0` | 0 | For a new file, `FOpen(name, "w")` starts with a zero-initialized directory entry. With the default preallocation count of zero, `f->de.clus` stays zero. If the caller closes the file without writing, `FClose` publishes that entry. Native open (`Kernel/BlkDev/DskCFile.HC:9`) · Preallocation (`Kernel/BlkDev/DskCFile.HC:50`) · Native close (`Kernel/BlkDev/DskCFile.HC:81`) |
| `data_area <= clus < volume_end` | 1 | Paladin uses the same allocation and write path for every new regular file. It allocates `max(1, ceil(size / 512))` sectors. For an empty file it writes one zero-filled sector, sets its bitmap bit, and records its cluster with `size = 0`. The file consumes 512 bytes of data space and reads back as zero bytes. [Allocation rule](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L639) · [Sector and bitmap writes](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L707) · [Zero-size read](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L809) |

Any other cluster value gives an invalid extent for allocation accounting. The empty-file sentinels apply only to regular files with a stored size of zero.

TempleOS’s disk checker counts `ceil(size / 512)` sectors for a regular file, so every zero-byte file contributes zero sectors regardless of its recorded cluster. Running `DskChk` with repair enabled can clear the bit for a Paladin-created empty file, leaving its directory entry and positive cluster intact. It still reads as empty, but its sector becomes available for reuse. Paladin’s verifier reports `live_marked_free` while that bit is clear. Native extent count (`Adam/ABlkDev/DskChk.HC:22`) · Native bitmap repair (`Adam/ABlkDev/DskChk.HC:89`) · [Paladin bitmap comparison](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/verify.rs#L382)

## 9. Reading a directory

### TempleOS name lookup

`RedSeaFileFind` reads the directory's first sector, takes `size` from slot zero, and reads the body from the same cluster using `size >> BLK_SIZE_BITS` sectors. With `BLK_SIZE_BITS = 9`, this is `floor(size / 512)`. A native directory must therefore declare a positive multiple of 512 bytes. For example, nine 64-byte slots including the end marker require a capacity of at least 1,024 bytes. Declaring 576 would make TempleOS read only the first eight slots. `RedSeaMkDir` rounds the initial capacity up to a sector boundary, and directory growth adds a full sector. Native lookup (`Kernel/BlkDev/FileSysRedSea.HC:174`) · Directory creation (`Kernel/BlkDev/FileSysRedSea.HC:605`) · Directory growth (`Kernel/BlkDev/FileSysRedSea.HC:382`)

In its in-memory copy, `RedSeaFileFind` sets slot zero's name to `.` followed by a NUL and begins the search **at slot zero**. This lets a lookup for `.` find the self-entry even when a subdirectory stores its own name there on disk. Lookup advances one 64-byte slot at a time, stops at the first zero-name terminator, and returns the first live, exact name match that satisfies the requested file or directory filter. Native search loop (`Kernel/BlkDev/FileSysRedSea.HC:181`)

### Paladin child listing

1. `RedSeaImage::read_dir` reads the sector at `byte_offset(dir_clus)` (§3) and checks that slot zero is a live directory record with a nonempty name. It uses the capacity declared in that self-entry (§6.3).
2. Paladin covers `max(1, ceil(size / 512))` sectors, reusing the first sector when it contains the whole body. This lets it inspect a readable directory with a partial-sector size while limiting the scan to the declared bytes.
3. The scan starts **at slot one** (byte 64). It returns complete 64-byte records in disk order and stops at the first zero-name terminator or when the next complete slot would exceed `size`. This raw listing includes a stored `..` record and any soft-deleted entries encountered before the stopping point. The verifier reports a missing zero-name terminator. It also reports a root self-record whose name differs from `.`, and continues checking reachable entries and bitmap allocations. In a non-root directory it also requires a live directory entry named `..` in slot one, even when native relocation has left its cluster pointing at the old parent location. [Directory reader](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L508) · [Slot iteration](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L594)

`paladinfs ls` filters out the names `.` and `..` and shows live children by default. An ordinary child in slot one of a legacy root therefore appears in the listing. On the stock ISO, the first three stored names in `/Kernel` are `Kernel`, `..`, and `BlkDev`. Skipping the self-entry prevents `/Kernel/Kernel` from matching slot zero, and the first child shown by `paladinfs ls /Kernel` is `BlkDev`. [Child filtering](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/walk.rs#L12)

Paladin reports `invalid_directory_capacity` if the self-record declares a size other than a positive multiple of 512 bytes. The verifier can still inspect complete records within a readable partial sector. Root listings, path-based root folder transfers and recipe imports to the root check the self-record's cluster against the boot record's `root_clus`. A mismatch stops the operation.

Autodetection skips a volume whose root clusters disagree. To inspect a standalone volume, run `paladinfs --image disk.img --offset 0 stat / --json` and compare the self-record's `clus` with `root_clus` from `paladinfs --image disk.img --offset 0 info --json`. Use the same explicit offset for `verify`, `ls /` and `tree /`. For an embedded volume, substitute the boot record's known byte offset in the current image. [Root probe](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs/detect.rs#L69) · [Root metadata](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L886) · [Traversal check](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L1102)

## 10. The `.Z` compression layer

**TempleOS disk reads and writes.** `FileAttr` sets the effective `RS_ATTR_COMPRESSED` bit when its argument ends in uppercase `.Z` and contains an earlier dot. Otherwise it clears the bit. When reading from RedSea on disk, it uses the entry’s basename. Thus `FileRead` expands `StartOS.HC.Z` and `README..Z` even if the stored bit is clear. A disk read of `host.Z` returns the stored bytes even if the bit is set. `FileWrite` applies the same basename rule before compressing the supplied bytes. Native suffix test (`Kernel/BlkDev/DskStrA.HC:22`) · Flag calculation (`Kernel/BlkDev/DskStrA.HC:238`) · RedSea read (`Kernel/BlkDev/FileSysRedSea.HC:228`) · FileWrite (`Kernel/BlkDev/DskFile.HC:86`)

**TempleOS resident cache.** A successful disk read of a `RESIDENT` file caches its stored bytes before expansion. On a cache hit, `FileRead` applies the suffix test to the cached full path, so a dot in a directory name can supply the earlier dot. In the native test, a resident `C:/Home/QA/A.B/host.Z` with its stored compression bit clear returned the 21 archive bytes on the first read and the seven expanded bytes `ABABABA` on the next. Resident writes also populate or update the cache. Cache lookup (`Kernel/BlkDev/DskFile.HC:10`) · Cache fill and expansion (`Kernel/BlkDev/DskFile.HC:63`) · Cache update (`Kernel/BlkDev/DskFile.HC:104`)

**Paladin.** For GUI preview and in-image decompression, a live regular file is an archive candidate if **either** the stored `COMPRESSED` bit (`0x0400`) is set **or** the name ends in uppercase `.Z`. One dot suffices. A lowercase `.z` needs the stored bit to qualify. When importing a file as stored bytes, Paladin sets the bit using the native two-dot rule, so a raw import of `host.Z` leaves it clear. An ordinary rename preserves the stored bytes and compression bit. Changing a suffix can therefore change recognition. The explicit **Compress** and **Decompress** actions convert the bytes. [Recognition predicate](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/dir.rs#L65) · [Import flag calculation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L657) · [Rename regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L5536)

When a proposed rename changes either the TempleOS disk-read rule or Paladin's preview rule, the GUI explains how each will read the new name. **Rename without converting** applies the name change with the original payload and attributes. For example, renaming an unflagged `host.HC` to `host.Z` makes Paladin try to expand the file, while a TempleOS disk read still returns its stored bytes.

**Read-only GUI previews.** Each result links to its regression test. The flag in the table is the entry’s stored `COMPRESSED` bit.

| Filename example | Valid, flag clear | Valid, flag set | Damaged, flag clear | Damaged, flag set |
|---|---|---|---|---|
| Extensionless (`host`, `flagged`) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L158) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L138) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L361) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L366) |
| `host.HC` | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L281) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L286) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L296) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L291) |
| `host.Z` | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L125) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L200) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L301) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L306) |
| `host.z` | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L153) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L195) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L311) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L316) |
| `host.HC.Z` | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L205) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L220) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L321) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L326) |
| `host.HC.z` | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L233) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L238) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L331) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L336) |
| `host..Z` | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L243) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L258) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L341) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L346) |
| `host..z` | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L271) | [Expanded](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L276) | [Stored only](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L351) | [Stored with error](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/readonly_tests.rs#L356) |

- **Expanded** opens by default and displays the original, uncompressed bytes.
- **Stored only** displays the stored bytes. The GUI offers no **Expanded** view and shows no decompression error.
- **Stored with error** displays the stored bytes in hex alongside the decompression error. The GUI checks the header and decodes the requested range, so this outcome applies when the initial preview encounters the damage. [Preview implementation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/panels/preview.rs#L84) · [Damaged single-dot preview regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/app/import_tests.rs#L203)

On a writable mount, a valid `/host.Z` with the flag clear also opens in **Expanded** view. Choosing **Decompress** or running `paladinfs --image disk.img decompress /host.Z` replaces `/host.Z` with `/host` if that name is available and the result fits. A decoding error during conversion leaves the original file intact. [Single-dot conversion regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/convert_file.rs#L128)

The archive uses the TempleOS LZW variant defined in `Kernel/Compress.HC`. The distribution includes a C++ expander at `Downloads/Linux/TOSZ.CPP`.

### 10.1 `.Z` header

The first 17 bytes of a compressed file are the `CArcCompress` header:

| Offset | Size | Type | Field |
|---:|---:|---|---|
| 0 | 8 | `I64` | `compressed_size` (total file size including header) |
| 8 | 8 | `I64` | `expanded_size` (size after decompression) |
| 16 | 1 | `U8` | `compression_type` (1=NONE, 2=7-BIT LZW, 3=8-BIT LZW) |
| 17+ | — | bytes | Stored payload or packed LZW codes |

### 10.2 Algorithm

The header counts bytes. Both sizes are signed little-endian integers. Require a complete 17-byte header, `compressed_size` equal to the archive's byte length, and a nonnegative `expanded_size`. Type 1 stores exactly `expanded_size` literal bytes after the header. Types 2 and 3 use the dictionary below. Reject other types.

For types 2 and 3, start at bit zero of the payload. To write a code of width `w`, append its bits from bit 0 through bit `w - 1`. Payload bit `p` occupies bit `p % 8` of byte `floor(p / 8)`. Read codes in the same order. Codes can cross byte boundaries, including when the width changes. For reproducible output matching Paladin and the examples below, zero-fill unused high bits of the last byte. The stream has no dictionary-reset or end code. The decoder stops when it has produced `expanded_size` bytes.

#### Shared dictionary

Start a fresh dictionary for each archive. Literal codes represent single bytes. Each installed phrase is a pair `(parent_code, suffix_byte)` representing the parent's byte string followed by the suffix. `children[c]` counts installed phrases whose parent is `c`. The procedures below share this state. `current` is the slot for the next insertion and `next_slot` is reserved one insertion ahead.

```text
initialize(literal_bits):
    first = 1 << literal_bits                 # literals occupy 0 through first - 1
    entry[0..4095] = EMPTY                   # inclusive indices
    children[0..4095] = 0
    current = first
    next_slot = first + 1
    cursor = first + 2
    width = literal_bits + 1
    next_width = width

install(parent, suffix):
    entry[current] = (parent, suffix)
    children[parent] += 1

advance():
    current = next_slot
    width = next_width
    if width < 12:
        next_slot = cursor
        cursor += 1
        if cursor == (1 << width):
            next_width = width + 1
    else:
        repeat:
            cursor += 1
            if cursor == 4096: cursor = first
        until children[cursor] == 0
        next_slot = cursor
        if entry[next_slot] != EMPTY:
            (parent, suffix) = entry[next_slot]
            children[parent] -= 1
            entry[next_slot] = EMPTY
```

For a seven-bit alphabet, the advance that reserves slot 255 leaves `current = 254` and `width = 8`. Incrementing `cursor` to 256 sets `next_width = 9`. The following advance promotes slot 255 to `current` and sets `width = 9`.

At the first promotion to width 12, `current` becomes 2047 and `cursor` is 2048. The first scan increments the cursor and reserves slot 2049. After slot 4095, the scan wraps to `first`. An empty slot or a leaf (an installed phrase with no children) qualifies for reuse. Evicting a leaf preserves every other phrase’s parent chain. An encoder that indexes installed pairs for lookup must remove the evicted pair from that index and add the new pair on installation. Native slot selection (`Kernel/Compress.HC:6`) · [Paladin dictionary](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/compression/table.rs#L87)

#### Encoding

Here `archive(type, payload)` prepends the header from §10.1 with `compressed_size = 17 + length(payload)` and `expanded_size = length(input)`. The bit budget applies only to the payload. `used_bits` starts at zero and each write increments it by the specified width. If using a fixed buffer for the payload, reserve `length(input) + 1` zeroed bytes for the possible final width increase. Emit only `ceil(used_bits / 8)` bytes for a compressed payload.

```text
encode(input):
    if input is empty: return archive(1, input)
    L = 7 if every input byte < 128 else 8
    initialize(L)
    used_bits = 0
    budget = 8 * length(input)
    phrase = input[0]
    for i from 1 through length(input) - 1:
        b = input[i]
        if an installed slot k has entry[k] == (phrase, b):
            phrase = k
        else:
            if used_bits + width > budget: return archive(1, input)
            write_code(phrase, width)
            install(phrase, b)
            phrase = b
            if i + 1 < length(input): advance()
    if used_bits + width > budget: return archive(1, input)
    write_code(phrase, next_width)
    return archive(2 if L == 7 else 3, packed payload)
```

On a miss on the final input byte, the encoder installs the pair and leaves the reserved slot and widths in place for the final write. A match consumes another byte without advancing the dictionary. The final budget check uses `width` and the final write advances by `next_width`. An exact fit passes. A width increase here can extend the rounded payload by one byte beyond the input length. Native encoder (`Kernel/Compress.HC:110`) · Native finish (`Kernel/Compress.HC:155`) · [Paladin encoder](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/compression/encode.rs#L160)

Paladin writes zero into that extra byte. TempleOS `CompressBuf` clears a buffer of exactly the 17-byte header plus the input length. Its bit writer combines each code with the existing bits using OR. When the rounded length extends past the cleared region, the native routine copies the extra byte without guaranteeing its value. The decoder's rule for a whole trailing byte is given below. Native buffer and copy (`Kernel/Compress.HC:288`) · Zero initialization (`Kernel/Mem/MAllocFree.HC:395`) · Bit writer (`Kernel/KUtils.HC:153`) · [Paladin regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/z_encode.rs#L41)

#### Decoding

For an LZW member with zero expanded bytes, require an empty payload and return an empty result. Otherwise initialize with `L = 7` for type 2 or `L = 8` for type 3. To expand a code, follow its parent links while the code is at least `first`, pushing each suffix onto a stack. Return the terminating literal followed by the stacked bytes in reverse push order. Reject undefined links, chains longer than the 4096-slot dictionary, and reads that run past the payload.

```text
initialize(L)
previous = read_code(width)
require previous < first
output = [previous]
while length(output) < expanded_size:
    code = read_code(next_width)
    if code == current:
        prior = expand(previous)
        phrase = prior followed by its first byte
    else:
        phrase = expand(code)
    require length(phrase) <= expanded_size - length(output)
    append phrase to output
    require previous < first or entry[previous] != EMPTY
    install(previous, phrase[0])
    advance()
    previous = code
```

The decoder learns the suffix for an insertion from the first byte of the phrase it has just decoded. When `code == current`, that phrase supplies its own first byte as the suffix. After decoding the full output, Paladin ignores unused high bits in the last consumed byte. It permits a single trailing `00` byte when the final code was a dictionary phrase (`previous >= first`), reading it ended on a byte boundary, and `next_width > width` after the final `advance()`. Any other trailing whole bytes make the archive invalid. Native expansion (`Kernel/Compress.HC:165`) · [Paladin decoder](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/compression/decode.rs#L100)

#### Worked example and boundary checks

For the seven ASCII bytes `ABABABA`, type 2 starts with `current = 128`, `next_slot = 129` and eight-bit codes. The encoder assigns codes 128, 129 and 130 to `AB`, `BA` and `ABA`. The decoder reconstructs each phrase one code later.

| Code on wire (decimal) | Phrase emitted by decoder | Encoder inserts when emitting this code | Decoder inserts after reading this code |
|---:|---|---|---|
| 65 | `A` | 128 = `A` + `B` | — |
| 66 | `B` | 129 = `B` + `A` | 128 = `A` + `B` |
| 128 | `AB` | 130 = `AB` + `A` | 129 = `B` + `A` |
| 130 | `ABA` | — (final code) | 130 = `AB` + `A` |

At the final code, the decoder's `current` is 130. It expands the previous phrase `AB` and appends its first byte `A`. The four output phrases concatenate to `ABABABA`. The complete 21-byte archive in hex is

```text
15 00 00 00 00 00 00 00   07 00 00 00 00 00 00 00   02   41 42 80 82
```

These vectors exercise transitions that the short example does not reach. Byte ranges below are inclusive.

| Input bytes | Expected encoding |
|---|---|
| `FF 00 FF 00 FF 00 FF` | Type 3, nine-bit codes 255, 0, 256, 258. The packed payload is `FF 00 00 14 08`. |
| `00` through `7D` in order, followed by `00 01` | Type 2, 128 input bytes. The payload is `00` through `7D`, then `80 00`. The decoder reads the final matched phrase (code 128) in eight bits. The encoder's final write accounts for nine, producing the trailing zero byte. |
| The 128 bytes `00` through `7F` in order, repeated 1,024 times | Type 2, 131,072 input bytes. The dictionary reaches 12 bits and wraps. The complete archive is 8,825 bytes with SHA-256 `657ac801642a10f3f28bd9cd8a3c84df871dd3c01e905812332fea305923ffa3`. |

On that last input, the first wrap skips slots 128 through 2047 because their phrases have children. It reserves slot 2048, still empty from the first transition to 12 bits. The next scan evicts the leaf in slot 3905. These are checkpoints for reproducing the archive before comparing the final checksum.

#### Paladin API

Paladin provides all three methods through `paladin_core::compression`. Use `compress` and `decompress` for byte buffers, `decompress_with_limit` for a fixed expanded-size budget, and `decompress_to` to write expanded bytes incrementally. `RedSeaImage::open` returns the stored file bytes. The directory entry's size measures the archive including its header.

`RedSeaImage::compress_file_in` and `decompress_file_in` convert a live file in its existing directory slot. Both preserve its timestamp and unrelated flags. Each expansion removes one archive layer. A resulting native archive name retains the compression flag. A file marked compressed solely by its attribute keeps its original name on expansion. Paladin expands `README..Z` to `README`. The archive header has no original filename, and both `README` and `README.` would compress to `README..Z`. In-image compression therefore rejects `README.` before changing the volume. A name such as `README.HC.` round-trips through `README.HC..Z`. The converted payload must fit in contiguous sectors. The writer can reuse the source allocation and releases sectors it no longer needs.

`RedSeaImage::convert_file_range_in` applies the same replacement rules to a byte range. For decompression, it decodes from the beginning through the requested end and stores only the selected bytes. If the range ends before the declared expanded length, later codes can remain unchecked. A range reaching or passing that length validates the entire archive before the replacement is committed.

## 11. Worked example: mounting and listing the root directory

The stock TempleOS 5.03 boot record stores `drv_offset = 88`, `bitmap_sects = 9`, and `root_clus = 98`. Paladin locates the same root directory in both images using the address translation in §3.

| Image being read | Boot record byte offset | Root directory byte offset |
|---|---:|---:|
| Complete stock ISO | 45,056 | `45,056 + (98 - 88) × 512 = 50,176` |
| Extracted RedSea volume | 0 | `0 + (98 - 88) × 512 = 5,120` |

On a native TempleOS file device starting at sector zero, the unchanged root cluster would still request sector 98, byte 50,176. The extracted volume's root is at sector 10, byte 5,120. Simply moving the boot record to byte zero leaves this discrepancy.

1. Read 512 bytes at the boot record byte offset. Check the signatures (§4) and the volume geometry (§3). Here `bitmap_base = 97` and `data_area = 98`, so the root starts at the first data sector and its first sector corresponds to bitmap bit one.
2. Read one sector at the calculated root directory byte offset. Parse its first 64 bytes as the self-entry. Its `size` is 1,536 bytes on the stock image. Read those three sectors starting at the same root byte offset.
3. For a live child listing, follow Paladin's scan in §9. Start at slot one, stay within the self-entry's size, and stop at the first slot whose first name byte (offset 2) is zero. Omit deleted entries (`attr & 0x0100`) and structural names.
4. For each child directory (`attr & 0x0010`), translate its stored `clus` with §3 and read its own self-entry as in §9. For a regular file, follow §8, including the zero-size case.

## 12. Write-path implementation notes

The `paladin_core::writer` module implements the following operations.

- **Free-run allocation.** Paladin selects the first contiguous run of clear bitmap bits large enough for the write. Before using it, the writer checks the proposed sectors against live file and directory extents reachable from the volume root. This also applies when a directory extends into the next sector or relocates. If any proposed sector already has a live owner, the operation fails and leaves the image unchanged. A copy checks all its proposed extents together. In-image conversion may reuse the source file's own sectors after checking for other owners. Tombstones and structural links do not claim storage.

  On short backing stores, a directory whose entire body is absent still claims the sectors described by its enclosing entry. A partially readable directory stops the ownership check because it may contain more live entries.

  Before appending, Paladin traces live directory entries from the boot root to confirm that the destination still exists. If only a deleted record refers to a folder, moving, creating or copying an entry into its saved cluster fails. The writer also checks that the destination exclusively owns the sector containing the new entry and, if the successor lies in a different sector, that sector too. An ownership conflict stops the operation before it commits any writes.

  A cross-directory move also checks that the source parent is reachable and exclusively owns the sector containing the source record. A saved source cluster can still contain its old directory listing after relocation. Callers that retain the cluster should refresh it before moving an entry.

- **Directory growth.** When a non-root directory needs another sector, Paladin walks live child-directory entries from the boot root to find the enclosing record by cluster. It skips files, tombstones and structural entries. The target must have a live `..` record in slot 1 and exactly one reachable directory entry referencing its cluster. This search applies only when a subdirectory grows. A directory whose entire body lies beyond the known end of the image contains no records to inspect. Other directory read failures, including a partially present body, prevent the writer from verifying uniqueness and stop growth.
  - **In-place extension.** When the next sector is free, the directory extends in place. For a subdirectory, Paladin records the new size in its self-entry and in its live parent's entry, and writes the current parent cluster into its own `..` record.
  - **Subdirectory relocation.** To relocate a subdirectory, Paladin reserves a new run and copies the body with the current parent cluster in slot 1. It updates each live child directory's `..`, publishes the new cluster and size in the live parent's entry, then releases the old run.
  - **Root relocation.** Root relocation updates the boot sector's `root_clus` and the immediate child directories' parent links. In the root body, Paladin updates a structural `..` or preserves the ordinary child that occupies slot 1 in an older Paladin image.

  Before relocating the root or a subdirectory, Paladin checks that it exclusively owns the old
  extent. An overlap with another live file or directory stops relocation before the first write.
  The same preflight covers each child sector whose `..` will change and the sector holding
  the enclosing record. In-place extension checks the growing directory's first sector and
  its enclosing record, along with the proposed new sector.
  Each immediate live child directory must have a self-record that identifies it and a declared
  size that covers slot 1. Slot 1 must contain a live directory record named `..`. Its cluster
  may be stale. A failed check leaves the image intact. Successful relocation updates `..` to the parent’s new cluster.

- **Creation and growth.** File and folder creation write the contents, mark the allocation and publish the parent entry. When the parent needs to grow, the writer stages growth and creation together. An allocation failure during planning leaves the image intact. On a staged commit I/O error, the writer attempts to restore the original bytes and directory references. If a write extended a short backing store, an unreferenced tail can remain because a generic seekable writer has no truncation operation.

- **Publishing a directory entry.** Paladin prepares the new entry with its first name byte held at zero, so readers still stop at the original slot. When the successor shares the same sector, this preparation also clears the entire successor record. When the successor starts the next sector, Paladin clears it there first if needed. Once both records are ready, a final write to the entry's sector changes only its first name byte. If a write accepts a prefix and then fails, a reader sees either the previous listing or the complete appended entry followed by the new end marker. A direct append can therefore report an I/O error after the entry has become visible.

- **Recursive deletion.** `rmdir_recursive_in` traces live directory links from the boot root before writing. The target, its ancestors and each descendant directory must have a unique live parent, apart from the boot root. Paladin ignores tombstones and structural parent links when counting incoming references. Before setting any deleted flag, it checks that each directory exclusively owns every sector the operation will change, including the sector holding the target in its parent. A live file that shares any of those sectors stops the deletion. For a valid subtree it stages the deleted flags in descendant-first order and retains the data and bitmap allocations.

- **Write failures.** `delete_in` and `rmdir_in` check that the live parent owns the record sector before updating it. Passing the former cluster of a relocated parent fails while that cluster is unreachable. RedSea has no journal. Power loss during a move can leave two records referencing one extent, or a directory with a stale parent or self record.

- **Rename and move.** `rename_in` and `move_in` append a record for the same file or directory extent and mark the old record deleted. Before growing the destination, a directory move resolves its ancestry through live child records from the boot root. This allows native directories with stale `..` clusters to remain move destinations. An ambiguous destination path or a move into the source directory or its descendants is rejected. Growing the destination can change the allocation bitmap and relocate the directory. Paladin stages growth, the new record, any changes to the moved directory's self-name and `..` link, and the source tombstone together. Call `rename_in_with_parent` to receive the live parent cluster for the next operation, including when a rename relocates a full directory. The separate `rename_in_place` operation updates the existing record without creating a tombstone. It checks that the parent is live, including for a same-name request. For a folder rename, it checks exclusive ownership of the parent record sector and the child's first sector, validates the child's self-record and stages the two name changes together.

  A planning error leaves the image unchanged. On a staged commit or flush error, Paladin attempts to restore the original sectors. Successful rollback preserves the original directory handles. An expandable backing store may retain unreferenced bytes beyond its original end. Devices without a measurable length require readable original sectors for every staged change. If restoration fails, the error includes both failures and the mount blocks further writes. Reopen and inspect the image before editing again.

- **Recursive directory copy.** `copy_dir_in(src_parent, src_name, dst_parent, dst_name)` copies the live subtree into new contiguous runs, one per file or directory. It preserves child order, filename bytes, attributes, timestamps, and stored file bytes, including compressed data. It omits deleted entries, writes each directory's own name in slot 0, and points its `..` entry at its new parent. A different name permits copying within the same parent. A source named `.config` can be copied as `config`. The supplied destination name and every live file or directory name reproduced in the subtree must satisfy §6.4. The writer rejects name collisions and destinations inside the source subtree. The return value identifies the destination parent after any relocation.

  When a source file has size zero, file and directory copies accept the empty-file representations in §8 and create an empty destination file with its own allocated sector.

  The writer copies file payloads and emits the new subtree's directory records in chunks of up to 128 KiB. Planning reads each source directory's complete body. If the destination parent relocates, the writer holds its old and enlarged bodies in memory together. The directory plan, allocation bitmap, and write index also consume memory. [Directory read](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L580) · [Destination growth](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/copy.rs#L153) · [Relocation buffer](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L2685)

  The writer stages destination growth, new bodies, and bitmap writes, then publishes the new parent entry last. The journal holds up to 1 MiB of original and replacement bytes in memory and spills to a temporary host file above that threshold. A staging error leaves the image intact. On a commit I/O error the writer attempts to restore every affected sector, including a partially written sector, and reports if restoration fails. The on-disk format provides no journal for recovery after power loss.

- **Host locking.** Callers using the writer must coordinate access to their backing store. The GUI holds exclusive write access to the image for the lifetime of a writable mount. On Windows it opens the image with read sharing. On Unix it takes an advisory exclusive file lock. A Unix file export takes the same lock on an existing destination and holds it through the rename. This protects mounted images reached through hard links or symbolic links as well.

### Interrupted formatting

Paladin writes the allocation bitmap first, then the empty root directory, then the 512-byte boot sector with byte 3 set to zero. A final one-byte write sets byte 3 to `0x88`. A blank image first mounts after that last write, when both required signatures are present (§4). [Formatter write order](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L248) · [Blank-image regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/interrupted_format.rs#L16)

| Progress of an in-place reformat on a valid RedSea volume | What Paladin can mount |
|---|---|
| During the bitmap and root writes, and through the first three bytes of the boot-sector write (offsets 0–2) | The old signatures and geometry still pass the mount checks. A file can remain readable even after the new bitmap marks its sectors free. Once the new root replaces the old one, the volume can mount with its old geometry and an empty root. |
| From the fourth byte of the boot-sector write (offset 3) until the final signature write | Clearing byte 3 removes the old `0x88`. Signature detection and mount both fail, even with the trailing `55 AA` present at offsets 510–511. |
| After the final one-byte write of `0x88` | The volume mounts with its new geometry, bitmap and empty root. |

The populated-volume regression checks every accepted byte count, including the last prefix that preserves the old signature and the first that clears it. These stages describe writes accepted by the backing store. Which writes survive a power loss depends on that store. [Populated-volume regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/interrupted_format.rs#L22) · [Mount checks](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/fs.rs#L175)

#### Creating a standalone image without replacement

With `replace = false`, `RedSeaFormatter::create_image_file` requires an unused destination path and formats a temporary file in the same directory. If a format write fails, Paladin removes the temporary file and returns the error without creating the destination. After formatting succeeds, Paladin flushes and syncs the temporary file, then publishes it only if the destination path is still unused. [Standalone image creation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L156) · [Temporary file and publication](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/iso.rs#L149)

The regression starts in an empty directory and interrupts a 32-sector format after each accepted byte count from 0 through 1,536. After every failure it checks both that the destination path is absent and that the directory is empty. When all 1,537 format bytes are accepted, the directory contains exactly one file, which mounts as a 32-sector RedSea volume. [First-time creation regression covering every write boundary](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/image_file_tests.rs#L68)

If another writer creates the destination during formatting and the file exists when Paladin tries to publish, `create_image_file` returns `RedSeaError::Io` with kind `std::io::ErrorKind::AlreadyExists`. Paladin preserves the competing file byte-for-byte and removes its own temporary file. The regression creates the competing file after the first successful write to the temporary image and verifies that only the competing file remains. [Publication with `persist_noclobber`](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/iso.rs#L171) · [Destination created during formatting regression](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/image_file_tests.rs#L129)

#### Replacing a standalone image

`RedSeaFormatter::create_image_file` with `replace = true` keeps an open handle to the locked original image and formats a temporary file in the same directory. If a format write fails, Paladin discards the temporary file. The original image remains byte-for-byte intact, so a previously mountable volume still opens with its original geometry and files. After a successful format, Paladin flushes and syncs the temporary file, then compares the original handle with a fresh handle to the file at the destination path. If both handles identify the same file, Paladin proceeds with the rename. [Standalone image creation](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs#L156) · [Staging and publication](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/iso.rs#L149)

The regression starts with a populated 16-sector image and requests a 32-sector replacement. It interrupts formatting after every byte count from 0 through 1,536. After each failure it compares the entire image with the original, remounts it, reads `/KEEP.TXT`, and checks that the temporary file was removed. Allowing all 1,537 format bytes, including the final signature byte, produces a mountable 32-sector replacement. [Replacement regression covering every write boundary](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/image_file_tests.rs#L26)

If another writer moves the original image aside and a different file occupies the destination path at the identity check, `create_image_file` returns `RedSeaError::Io` with kind `std::io::ErrorKind::Other` and the message `output changed while building the image`. Paladin removes its temporary file. The original image at its new path and the competing file at the destination both retain their exact bytes. The regression makes this swap after the first staging write and verifies that only those two files remain. [File identity check](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/iso.rs#L155) · [Regression for a destination changed during replacement](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer/image_file_tests.rs#L154)

### Current limitations

- **Repair and space reclamation.** Paladin’s read-only verifier checks directory structure and allocation integrity. When the live tree can be accounted for, it reports the bytes allocated outside live extents. These can include sectors retained after Paladin soft deletion or left allocated by an interrupted write. Paladin does not repair inconsistencies or reclaim this space. [Bitmap accounting](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/verify.rs#L400)
- **First-fit allocation.** The Paladin writer chooses the first free run large enough for the requested extent.
- **Atomic in-place reformatting.** `format` has no rollback. Standalone images support [replacement through a temporary file](#replacing-a-standalone-image).

## 13. Implementation status

- **Reader.** The oracle suite reads ten named files from the 2017-11-20 TempleOS ISO, including `/Kernel/BlkDev/FileSysRedSea.HC.Z`, and compares their stored bytes with a native FAT32 extraction. The stock ISO contains 651 live regular files and 58 directories including the root, with no reachable tombstones or empty regular files. Tests on constructed images cover deleted entries, reused names, non-ASCII filename bytes and searches that skip deleted directories. [Stock ISO comparison](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/oracle.rs#L68) · [Reused names](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/cli_offsets.rs#L1452) · [Raw filename bytes](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/cli_offsets.rs#L1575) · [Deleted search](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/cli_offsets.rs#L1755)

- **Writer.** Paladin implements formatting, allocation, directory growth, file and folder creation, rename, move, soft deletion and recursive copy. The following tests check these operations.
  - The [writer tests](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/writer.rs) read back formatted volumes and check directory records, file contents and bitmap updates.
  - The opt-in [QEMU test](https://github.com/fullread/Paladin/blob/v1.1.0/tools/templeos_roundtrip.py) exercises the native TempleOS driver. The guest reads a Paladin-created file from a writable IDE disk and overwrites it. Paladin reopens the disk and checks the resulting bytes and volume integrity.
  - The [recursive copy suite](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/copy_dir.rs) exercises independent allocation, parent links, destination relocation, and rollback after interrupted writes. The ISO oracle test also copies `/Kernel/BlkDev` in memory and compares the copied `FileSysRedSea.HC.Z` to the FAT32 extract.
  - Regression tests exercise moves through a stale native parent link and interrupt directory appends at every partial-write boundary, both within a sector and across sectors. [Live parent chain](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/native_parent.rs#L152) · [Same-sector append](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/relocation_writes.rs#L308) · [Cross-sector append](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/tests/relocation_writes.rs#L315)

- **Test corpus.** The 2017-11-20 TempleOS ISO is the primary reference image. The `src-terry/` directory contains an independent FAT32 extraction from the TempleOS installer for byte-for-byte comparison. Development runs can skip missing local fixtures. Set `PALADIN_REQUIRE_ORACLES=1` for release checks that require the stock ISO and independent reference files.

- **CLI.** `paladinfs volumes` lists each detected volume's byte offset, size and TempleOS boot status. `info` reports the selected volume's boot fields and status. Each object in `volumes --json` and the single object in `info --json` include `boot_status` (`bootable`, `not_bootable` or `unknown`) and a human-readable `boot_detail`. Paladin inspects boot structures without executing the loader. `space` summarizes bitmap usage and `verify` checks integrity. Use `ls`, `stat`, `find` and `tree` to inspect directory entries.

  Both `cat` and `extract` accept `--skip-bytes S` to skip the first S bytes and `--max-bytes N` to select up to N remaining bytes. The options count stored bytes by default and expanded bytes with `--decompress`. A skip at or beyond EOF yields an empty result. A short expanded read may leave later archive codes unchecked. The JSON form of `cat` reports the absolute in-image `source_path`, the `byte_count` of the returned contents, and those contents in `contents_base64` using standard padded base64 without line breaks. A successful `extract` creates or replaces the host file with the selected bytes, including a zero-byte file for an empty range. Its `--json` report contains the absolute in-image `source_path`, the supplied host `output_path`, and the number of bytes saved in `bytes_written`.

  In both commands, `source_path` is display text. Invalid UTF-8 sequences appear as U+FFFD. For those paths the JSON also includes `source_path_bytes`, the exact absolute path as an array of byte values. Use that array with `--path-bytes` to select the same name again. [Extract JSON](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1007) · [Cat JSON](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1048)

- **GUI preview.** **Skip bytes** sets the starting offset in a live file's stored or expanded bytes. **Keep bytes** sets the maximum length to display. **Apply** displays up to one MiB beginning at that offset. With both fields blank, the preview opens at byte zero. The two archive views retain their own ranges. Hex addresses are offsets within the selected representation.

  A stored page reads the sectors covering the requested range. Expansion requires the entire stored archive. The initial preview can reuse the stored prefix if it contains the whole archive. For subsequent expanded pages, a read-only mount rereads the archive. A writable mount can reuse a complete stored view. LZW decoding starts at the first code, discards skipped output, and runs through the requested end. [Archive input](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/panels/preview.rs#L38) · [Page selection](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-gui/src/panels/preview.rs#L118) · [Range decoder](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/compression/decode.rs#L62)

  The page size is the applied **Keep bytes** count, capped at one MiB. **First** jumps to offset zero. For a nonempty representation and positive page size, **Last** jumps to the largest multiple of the page size strictly below its byte length. Both jumps use byte zero as their origin even after a manually entered offset. **Previous** and **Next** move by the page size, including on a short final page. **Previous** clamps to zero and steps back from EOF if the applied skip reached or exceeded EOF. **Next** is available only when its starting offset falls before EOF. A zero page size or pending edits that change the range disable paging.

  In a live preview, Page Up and Page Down invoke **Previous** and **Next**. Home and End invoke **First** and **Last**. The same range and boundary rules apply in Hex and Text. These shortcuts use unmodified keys and pause while editing a numeric field or interacting with a menu or dialog.

  **Page X of Y** counts the pages in the active representation, including a partial final page. The current page contains the first displayed byte. A starting offset at or beyond EOF shows the final page number. An empty representation or zero page size shows **Page 0 of 0**. When paging is available, **Ctrl+G** (also **Command+G** on macOS) focuses **Go to page**. The field accepts a decimal page number from 1 through Y. Clicking **Go** or pressing **Enter** jumps to byte offset `(page_number - 1) * page_size` and updates **Skip bytes**. While the field has focus, **Escape** clears its draft and releases focus so paging shortcuts resume from the displayed offset.

- **GUI preview export.** Save As writes stored or expanded bytes to a host file. Its range fields are independent of the displayed range and the one-MiB display limit. Leaving both fields blank exports the whole selected representation.

  On a read-only mount, Save As acquires a stable reader after the destination picker closes and rechecks the directory path and selected record before copying bytes. If another editor moved the parent folder or changed the record, the export stops before publishing the host file.

- **In-image conversion.** With `--image`, `compress PATH` and `decompress PATH` replace a live file using the naming, timestamp and allocation rules in §10.2. Both accept `--skip-bytes S` and `--max-bytes N`. Compression creates an archive of the selected stored bytes. Decompression writes the selected expanded bytes. Conversion discards all unselected content.

  With `--json`, `original_path` and `resulting_path` display absolute paths with U+FFFD for invalid UTF-8 sequences. For each path containing invalid UTF-8, the command also returns its exact bytes in `original_path_bytes` or `resulting_path_bytes`, respectively. `stored_size_before` counts the complete source member's stored bytes and `stored_size_after` counts the replacement's stored bytes, including any archive header and excluding sector padding. [Conversion JSON](https://github.com/fullread/Paladin/blob/v1.1.0/paladin-core/src/bin/paladinfs.rs#L1103)

  The GUI's **Compress** and **Decompress** dialogs apply the same range and replacement rules. Each defaults to the whole file.

- **Standalone host archives.** `compress INPUT OUTPUT` and `decompress INPUT OUTPUT` take host paths and process the whole file by default. Both accept `--skip-bytes S` for a zero-based start and `--max-bytes N` for a byte limit. Compression selects bytes from the uncompressed input. Its `--json` report gives the supplied paths, the selected byte count in `input_size_bytes`, and the complete archive length including its header in `output_size_bytes`. An empty selection creates a valid 17-byte archive. Decompression selects expanded bytes. Its `input_size_bytes` counts the entire archive and `output_size_bytes` counts the selected bytes saved to the host file.
