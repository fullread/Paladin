use std::io::{Read, Seek};
use std::ops::Range;

use super::{SpaceUsage, bit};
use crate::{BootSector, RedSeaError, RedSeaImage, Result, SECTOR_SIZE};

/// A contiguous range of RedSea sectors. The end is exclusive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllocationRegion {
    /// Absolute RedSea sector numbers, in the same coordinates as root_clus.
    pub sectors: Range<i64>,
    /// Sectors occupied by the boot sector and allocation bitmap.
    pub metadata: u64,
    /// Data sectors whose bitmap bit is set, including retained deletions.
    pub allocated: u64,
    /// Data sectors whose bitmap bit is clear.
    pub free: u64,
}

/// A read-only snapshot of the allocation bitmap for a single mounted volume.
pub struct AllocationMap {
    boot: BootSector,
    bitmap: Vec<u8>,
    // Prefix counts make arbitrary range queries independent of the volume size.
    // One u64 per 512 bitmap bytes adds about 1.6% to the raw bitmap size.
    allocated_before_page: Vec<u64>,
    usage: SpaceUsage,
    largest_free: Option<Range<i64>>,
}

fn read_bitmap<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<(Vec<u8>, u64)> {
    let sectors = image.boot().sects;
    let capacity = sectors
        .unsigned_abs()
        .checked_mul(SECTOR_SIZE as u64)
        .ok_or(RedSeaError::InvalidField {
            field: "sects",
            value: sectors,
        })?;
    Ok((image.read_bitmap()?, capacity))
}

/// Return the total free space and the length of the largest contiguous
/// free run, both in bytes, as recorded in the bitmap at scan time.
///
/// Treat the largest run as an estimate when planning an import. Growing the
/// parent directory can consume sectors before file allocation. The writer
/// also rejects a proposed run if a live file or directory already owns it.
///
/// # Errors
/// Returns a read error if the allocation bitmap cannot be read, or a geometry error for
/// a volume whose capacity in bytes is unrepresentable.
pub fn space_usage<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<SpaceUsage> {
    let (bitmap, capacity) = read_bitmap(image)?;
    Ok(summarize(*image.boot(), &bitmap, capacity).0)
}

fn summarize(
    boot: BootSector,
    bitmap: &[u8],
    capacity_bytes: u64,
) -> (SpaceUsage, Option<Range<i64>>) {
    let mut free = 0;
    let mut run_start = boot.data_area();
    let mut longest = run_start..run_start;
    for sector in boot.data_area()..boot.volume_end() {
        if bit(bitmap, boot, sector) {
            run_start = sector + 1;
        } else {
            free += 1;
            if sector + 1 - run_start > longest.end - longest.start {
                longest = run_start..sector + 1;
            }
        }
    }
    let usage = SpaceUsage {
        capacity_bytes,
        free_bytes: free * SECTOR_SIZE as u64,
        largest_free_extent_bytes: (longest.end - longest.start).unsigned_abs()
            * SECTOR_SIZE as u64,
    };
    (usage, (!longest.is_empty()).then_some(longest))
}

impl AllocationMap {
    /// Read the mounted volume's allocation bitmap and measure its free extents.
    ///
    /// # Errors
    /// Returns an error if the bitmap cannot be read or the capacity is unrepresentable.
    pub fn read<R: Read + Seek>(image: &mut RedSeaImage<R>) -> Result<Self> {
        let boot = *image.boot();
        let (bitmap, capacity) = read_bitmap(image)?;
        let (usage, largest_free) = summarize(boot, &bitmap, capacity);
        let mut allocated_before_page = Vec::with_capacity(bitmap.len() / SECTOR_SIZE + 1);
        let mut allocated = 0;
        allocated_before_page.push(allocated);
        for page in bitmap.chunks(SECTOR_SIZE) {
            allocated += set_bits(page);
            allocated_before_page.push(allocated);
        }
        Ok(Self {
            boot,
            bitmap,
            allocated_before_page,
            usage,
            largest_free,
        })
    }

    /// Absolute sector range of the boot record, bitmap, and data area combined.
    #[must_use]
    pub fn sectors(&self) -> Range<i64> {
        self.boot.drv_offset..self.boot.volume_end()
    }

    /// Volume capacity, total free bytes, and largest contiguous free extent.
    #[must_use]
    pub fn usage(&self) -> SpaceUsage {
        self.usage
    }

    /// First of the longest free sector ranges, or None on a full volume.
    #[must_use]
    pub fn largest_free_run(&self) -> Option<Range<i64>> {
        self.largest_free.clone()
    }

    /// Split the visible part of a range into at most `limit` adjacent regions.
    /// Regions cover the volume intersection exactly. Zero limit yields no regions.
    #[must_use]
    pub fn regions(&self, range: Range<i64>, limit: u16) -> Vec<AllocationRegion> {
        let mut start = range.start.max(self.boot.drv_offset);
        let end = range.end.min(self.boot.volume_end());
        if start >= end || limit == 0 {
            return Vec::new();
        }
        let len = end - start;
        let limit = i64::from(limit);
        let step = len / limit + i64::from(len % limit != 0);
        let mut regions = Vec::new();
        while start < end {
            let next = start.saturating_add(step).min(end);
            let data_start = self.boot.data_area().clamp(start, next);
            let allocated = if data_start == next {
                0
            } else {
                self.rank(next) - self.rank(data_start)
            };
            regions.push(AllocationRegion {
                sectors: start..next,
                metadata: (data_start - start).unsigned_abs(),
                allocated,
                free: (next - data_start).unsigned_abs() - allocated,
            });
            start = next;
        }
        regions
    }

    // Count set bits preceding the given data sector (possibly the exclusive end).
    fn rank(&self, sector: i64) -> u64 {
        let index = (sector - (self.boot.data_area() - 1)).unsigned_abs();
        let byte = usize::try_from(index / 8).expect("validated in-memory bitmap index");
        let page = byte / SECTOR_SIZE;
        let mut count =
            self.allocated_before_page[page] + set_bits(&self.bitmap[page * SECTOR_SIZE..byte]);
        if !index.is_multiple_of(8) {
            count += u64::from((self.bitmap[byte] & ((1 << (index % 8)) - 1)).count_ones());
        }
        count
    }
}

fn set_bits(bytes: &[u8]) -> u64 {
    bytes.iter().map(|b| u64::from(b.count_ones())).sum()
}
