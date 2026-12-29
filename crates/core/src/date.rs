//! Calendar arithmetic on FILETIME ticks (100 ns since 1601-01-01 UTC), proleptic Gregorian.

pub const TICKS_PER_SEC: u64 = 10_000_000;
pub const TICKS_PER_DAY: u64 = 86_400 * TICKS_PER_SEC;
const TICKS_PER_DAY_I: i64 = TICKS_PER_DAY as i64;

/// Days from 0000-03-01 to 1601-01-01.
const EPOCH_1601: i64 = 584_694;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i32,
    /// 1..=12
    pub month: u32,
    /// 1..=31
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Day number since 1601-01-01 (which was a Monday).
pub fn day_from_date(year: i32, month: u32, day: u32) -> i64 {
    // Years start in March, so the leap day is the last day of the year.
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - EPOCH_1601
}

/// Inverse of [`day_from_date`]: (year, month, day).
pub fn date_from_day(day: i64) -> (i32, u32, u32) {
    let z = day + EPOCH_1601;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year as i32,
        month as u32,
        (doy - (153 * mp + 2) / 5 + 1) as u32,
    )
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Monday = 0 ... Sunday = 6.
pub fn weekday(day: i64) -> u32 {
    day.rem_euclid(7) as u32
}

fn local_ticks(filetime: u64, utc_offset_secs: i32) -> i64 {
    let ticks = i64::try_from(filetime).unwrap_or(i64::MAX);
    ticks.saturating_add(i64::from(utc_offset_secs) * TICKS_PER_SEC as i64)
}

/// Local calendar day a time stamp falls on.
pub fn local_day(filetime: u64, utc_offset_secs: i32) -> i64 {
    local_ticks(filetime, utc_offset_secs).div_euclid(TICKS_PER_DAY_I)
}

/// First tick of a local calendar day, clamped to the FILETIME range.
pub fn day_start(day: i64, utc_offset_secs: i32) -> u64 {
    let ticks = i128::from(day) * i128::from(TICKS_PER_DAY)
        - i128::from(utc_offset_secs) * i128::from(TICKS_PER_SEC);
    ticks.clamp(0, i128::from(u64::MAX)) as u64
}

pub fn to_local(filetime: u64, utc_offset_secs: i32) -> DateTime {
    let ticks = local_ticks(filetime, utc_offset_secs);
    let (year, month, day) = date_from_day(ticks.div_euclid(TICKS_PER_DAY_I));
    let secs = (ticks.rem_euclid(TICKS_PER_DAY_I) / TICKS_PER_SEC as i64) as u32;
    DateTime {
        year,
        month,
        day,
        hour: secs / 3600,
        minute: secs / 60 % 60,
        second: secs % 60,
    }
}

/// Local date as "yyyy-mm-dd".
pub fn iso_date(filetime: u64, utc_offset_secs: i32) -> String {
    let d = to_local(filetime, utc_offset_secs);
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::filetime_from_unix;

    #[test]
    fn known_days() {
        assert_eq!(day_from_date(1601, 1, 1), 0);
        assert_eq!(day_from_date(1970, 1, 1), 134_774);
        assert_eq!(weekday(0), 0);
        assert_eq!(weekday(day_from_date(1970, 1, 1)), 3, "a Thursday");
        assert_eq!(weekday(day_from_date(2024, 2, 29)), 3);
        assert_eq!(day_from_date(1600, 12, 31), -1);
        assert_eq!(date_from_day(-1), (1600, 12, 31));
    }

    #[test]
    fn every_day_for_800_years_round_trips() {
        let (mut y, mut m, mut d) = (1601, 1, 1);
        for day in 0..800 * 366 {
            assert_eq!(date_from_day(day), (y, m, d));
            assert_eq!(day_from_date(y, m, d), day);
            d += 1;
            if d > days_in_month(y, m) {
                d = 1;
                m += 1;
            }
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
    }

    #[test]
    fn local_time() {
        let t = filetime_from_unix(1_709_164_799); // 2024-02-28 23:59:59 UTC
        let utc = DateTime {
            year: 2024,
            month: 2,
            day: 28,
            hour: 23,
            minute: 59,
            second: 59,
        };
        assert_eq!(to_local(t, 0), utc);
        assert_eq!(iso_date(t, 7200), "2024-02-29");
        assert_eq!(iso_date(t, -86_400), "2024-02-27");
        let day = local_day(t, 7200);
        assert_eq!(local_day(day_start(day, 7200), 7200), day);
        assert_eq!(local_day(day_start(day, 7200) - 1, 7200), day - 1);
    }

    #[test]
    fn extremes_do_not_panic() {
        for t in [0, 1, u64::MAX] {
            for off in [i32::MIN, -43_200, 0, 50_400, i32::MAX] {
                iso_date(t, off);
                day_start(local_day(t, off), off);
            }
        }
        assert_eq!(day_start(i64::MIN, 0), 0);
        assert_eq!(day_start(i64::MAX, 0), u64::MAX);
    }
}
