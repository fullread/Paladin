//! Calendar conversion for TempleOS directory timestamps.

use std::{fmt, str::FromStr};

/// A TempleOS calendar date and clock time at the precision displayed by Paladin.
/// Comparisons use the stored day and whole second within that day.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CDateTime {
    day: i32,
    seconds: u64,
}

impl CDateTime {
    /// Decode the eight little-endian bytes in a RedSea directory record.
    #[must_use]
    pub fn from_bytes(raw: &[u8; 8]) -> Self {
        const SECONDS_PER_DAY: u64 = 86_400;
        const UNITS_PER_SECOND: u64 = 10_000;

        let day = i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let ticks = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        // Struct2Date rounds down to 1/2^32 of a day. Date2Struct adds one
        // ten-thousandth when converting back to recover the original second.
        let units = ((u64::from(ticks) * SECONDS_PER_DAY * UNITS_PER_SECOND) >> 32) + 1;
        // Keep the correction inside the recorded day for its final few ticks.
        let seconds = (units / UNITS_PER_SECOND).min(SECONDS_PER_DAY - 1);
        Self { day, seconds }
    }

    /// Parse a TempleOS calendar date as midnight on that day.
    ///
    /// # Errors
    /// Returns an error for an invalid date, a time component, or a date
    /// outside the on-disk range.
    pub fn parse_date(date: &str) -> Result<Self, &'static str> {
        const DATE_FORMAT: &str = "expected a date in YYYY-MM-DD format";
        const OUT_OF_RANGE: &str = "date is outside the RedSea day range";
        // Split from the right so a negative year retains its sign.
        let (year_month, dom) = date.rsplit_once('-').ok_or(DATE_FORMAT)?;
        let (year, month) = year_month.rsplit_once('-').ok_or(DATE_FORMAT)?;
        let digits = year.strip_prefix('-').unwrap_or(year);
        if digits.len() < 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return Err(DATE_FORMAT);
        }
        // Every date that fits the on-disk signed day also has an i32 year.
        let year = i64::from(year.parse::<i32>().map_err(|_| OUT_OF_RANGE)?);
        let month = parse_pair(month).ok_or(DATE_FORMAT)?;
        if !(1..=12).contains(&month) {
            return Err("month must be in 01..12");
        }
        let starts = month_starts(year);
        let index = usize::from(month - 1);
        let dom = i64::from(parse_pair(dom).ok_or(DATE_FORMAT)?);
        if !(1..=starts[index + 1] - starts[index]).contains(&dom) {
            return Err("day does not exist in that month");
        }
        let day =
            i32::try_from(year_start(year) + starts[index] + dom - 1).map_err(|_| OUT_OF_RANGE)?;
        Ok(Self { day, seconds: 0 })
    }

    /// Whether both timestamps fall on the same recorded calendar day.
    #[must_use]
    pub fn same_day(self, other: Self) -> bool {
        self.day == other.day
    }

    /// Signed number of days since 0000-01-01 in the TempleOS calendar.
    #[must_use]
    pub fn day_number(self) -> i32 {
        self.day
    }
}

/// Parse a calendar date, optionally followed by a space or `T` and a
/// 24-hour clock time (`HH:MM:SS`). A date alone denotes midnight.
impl FromStr for CDateTime {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once([' ', 'T']) {
            Some((date, clock)) => Ok(Self {
                seconds: parse_clock(clock)?,
                ..Self::parse_date(date)?
            }),
            None => Self::parse_date(s),
        }
    }
}

fn parse_pair(value: &str) -> Option<u8> {
    match value.as_bytes() {
        [a, b] if a.is_ascii_digit() && b.is_ascii_digit() => Some((a - b'0') * 10 + (b - b'0')),
        _ => None,
    }
}

fn parse_clock(clock: &str) -> Result<u64, &'static str> {
    const CLOCK_FORMAT: &str = "expected a time in HH:MM:SS format";
    let (hour, rest) = clock.split_once(':').ok_or(CLOCK_FORMAT)?;
    let (minute, second) = rest.split_once(':').ok_or(CLOCK_FORMAT)?;
    let [Some(hour), Some(minute), Some(second)] = [hour, minute, second].map(parse_pair) else {
        return Err(CLOCK_FORMAT);
    };
    if hour >= 24 || minute >= 60 || second >= 60 {
        return Err("time must be in 00:00:00..23:59:59");
    }
    Ok(u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second))
}

/// Format a little-endian TempleOS `CDate` as `YYYY-MM-DD HH:MM:SS` in
/// the recorded time, without applying a host time zone offset.
///
/// The raw calendar maps eight zero bytes to midnight on 0000-01-01.
/// Paladin treats that pattern as an unset entry timestamp. Callers
/// formatting entry metadata should check for all-zero bytes first.
#[must_use]
pub fn format_cdate(raw: &[u8; 8]) -> String {
    CDateTime::from_bytes(raw).to_string()
}

impl fmt::Display for CDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let day = i64::from(self.day);
        // Kernel/KDate.HC estimates the year from the 4,000-year mean.
        // Around New Year that estimate can land in either adjacent year.
        let mut year = (day + 1) * 100_000 / 36_524_225;
        if day < year_start(year) {
            year -= 1;
        } else if day >= year_start(year + 1) {
            year += 1;
        }
        let first = year_start(year);
        let starts = month_starts(year);
        let day_of_year = day - first;
        let month = starts.partition_point(|&start| start <= day_of_year);
        let day_of_month = day_of_year - starts[month - 1] + 1;

        let seconds = self.seconds;
        let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        let year_width = if year < 0 { 5 } else { 4 };
        write!(
            f,
            "{year:0year_width$}-{month:02}-{day_of_month:02} {hour:02}:{minute:02}:{second:02}"
        )
    }
}

// The final offset is the end of December, for validating day-of-month.
fn month_starts(year: i64) -> &'static [i64; 13] {
    if year_start(year + 1) - year_start(year) == 366 {
        &[0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335, 366]
    } else {
        &[0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365]
    }
}

// YearStartDate uses signed division truncated toward zero, including
// for years before the epoch. Years divisible by 4,000 are common years.
fn year_start(year: i64) -> i64 {
    let previous = year - 1;
    year * 365 + previous / 4 - previous / 100 + previous / 400 - previous / 4000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn midnight(day: i32) -> String {
        format_cdate(&(i64::from(day) << 32).to_le_bytes())
    }

    #[test]
    fn calendar_boundaries_follow_templeos_year_start() {
        for (day, expected) in [
            (-1, "-0001-12-31"),
            (0, "0000-01-01"),
            (59, "0000-03-01"),
            (1_519, "0004-02-29"),
            (37_984, "0104-01-01"),
            (694_019, "1900-03-01"),
            (730_543, "2000-02-29"),
            (1_461_028, "4000-03-01"),
            (i32::MIN, "-5879615-06-14"),
            (i32::MAX, "5879614-07-20"),
        ] {
            assert_eq!(midnight(day), format!("{expected} 00:00:00"));
            assert_eq!(expected.parse::<CDateTime>().unwrap().day, day);
        }
    }

    #[test]
    fn bounds_compare_at_the_displayed_second() {
        let iso = CDateTime::from_bytes(&[0x65, 0x7c, 0xe8, 0xe1, 0x5c, 0x3e, 0x0b, 0]);
        assert_eq!(iso, "2017-06-16 21:10:44".parse().unwrap());
        assert_eq!(iso, "2017-06-16T21:10:44".parse().unwrap());
        assert!(iso > "2017-06-16T21:10:43".parse().unwrap());
        assert!(iso < "2017-06-16T21:10:45".parse().unwrap());
        assert_eq!("2000-02-29".parse::<CDateTime>().unwrap().seconds, 0);
    }

    #[test]
    fn rejects_invalid_bounds_without_normalizing_them() {
        for invalid in [
            "",
            "2017",
            "20-01-01",
            "2017-1-01",
            "2017-00-01",
            "2017-13-01",
            "2017-01-00",
            "2017-04-31",
            "2017-01-32",
            "1900-02-29",
            "4000-02-29",
            "0000-02-29",
            "2017-01-01T",
            "2017-01-01T12:00",
            "2017-01-01 24:00:00",
            "2017-01-01T12:60:00",
            "2017-01-01T00:00:60",
            "2017-01-01T12:00:00Z",
            "2017-01-01T00:00:00.1",
            "2017-01-01T00:00:00+01:00",
            "-5879615-06-13",
            "5879614-07-21",
            "999999999999999999999999-01-01",
        ] {
            assert!(invalid.parse::<CDateTime>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn stock_iso_file_preserves_the_original_whole_second() {
        // /StartOS.HC.Z on Terry's 2017-11-20 ISO. Truncating the
        // binary fraction directly to seconds would display 21:10:43.
        let raw = [0x65, 0x7c, 0xe8, 0xe1, 0x5c, 0x3e, 0x0b, 0x00];
        assert_eq!(format_cdate(&raw), "2017-06-16 21:10:44");
    }

    #[test]
    fn fraction_spans_one_day_even_at_the_upper_limit() {
        for (ticks, expected) in [
            (1_u32, "00:00:00"),
            (1 << 30, "06:00:00"),
            (1 << 31, "12:00:00"),
            (u32::MAX, "23:59:59"),
        ] {
            let raw = u64::from(ticks).to_le_bytes();
            assert_eq!(format_cdate(&raw), format!("0000-01-01 {expected}"));
        }
    }
}
