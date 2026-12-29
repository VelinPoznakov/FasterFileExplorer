//! Conversions between FILETIME ticks (UTC) and the time stamps found in .zip files.
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use zip::DateTime;

/// 1601-01-01 to 1970-01-01 in 100 ns units.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;

pub(super) fn from_unix(seconds: i32) -> u64 {
    (UNIX_EPOCH + i64::from(seconds) * 10_000_000) as u64
}

/// DOS times are local, by the rules of the time zone in effect at that date. 0 if invalid.
pub(super) fn from_dos(time: DateTime) -> u64 {
    let local = SYSTEMTIME {
        wYear: time.year(),
        wMonth: time.month().into(),
        wDay: time.day().into(),
        wHour: time.hour().into(),
        wMinute: time.minute().into(),
        wSecond: time.second().into(),
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut ticks = FILETIME::default();
    // SAFETY: valid pointers to plain structures; `None` means the current time zone settings.
    let ok = unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc)
            .and_then(|()| SystemTimeToFileTime(&utc, &mut ticks))
    };
    if ok.is_err() {
        0
    } else {
        u64::from(ticks.dwHighDateTime) << 32 | u64::from(ticks.dwLowDateTime)
    }
}

/// `None` outside of 1980..=2107.
pub(super) fn to_dos(ticks: u64) -> Option<DateTime> {
    let ticks = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: as above.
    unsafe {
        FileTimeToSystemTime(&ticks, &mut utc)
            .and_then(|()| SystemTimeToTzSpecificLocalTime(None, &utc, &mut local))
    }
    .ok()?;
    let byte = |v: u16| u8::try_from(v).unwrap_or(0);
    DateTime::from_date_and_time(
        local.wYear,
        byte(local.wMonth),
        byte(local.wDay),
        byte(local.wHour),
        byte(local.wMinute),
        byte(local.wSecond),
    )
    .ok()
}

/// Exact UTC times (modified, created) from the extra data of a central directory record. The NTFS field has both, the
/// "extended timestamp" only the first one.
pub(super) fn from_extra(mut extra: &[u8]) -> (Option<u64>, Option<u64>) {
    const NTFS: u16 = 0x000A;
    const EXTENDED: u16 = 0x5455;
    let mut unix = None;
    while let Some((&[id0, id1, len0, len1], rest)) = extra.split_first_chunk::<4>() {
        let Some((data, rest)) =
            rest.split_at_checked(usize::from(u16::from_le_bytes([len0, len1])))
        else {
            break;
        };
        extra = rest;
        match u16::from_le_bytes([id0, id1]) {
            // Reserved (4 bytes), tag 1, size 24, then modified, accessed, created.
            NTFS => {
                let at = |i: usize| {
                    data.get(i..i + 8)
                        .and_then(|b| Some(u64::from_le_bytes(b.try_into().ok()?)))
                };
                if data.get(4..8) == Some(&[1, 0, 24, 0])
                    && let (Some(modified), Some(created)) = (at(8), at(24))
                {
                    let known = |t: u64| (t != 0 && t <= i64::MAX as u64).then_some(t);
                    return (known(modified), known(created));
                }
            }
            EXTENDED => {
                if let [flags, a, b, c, d, ..] = *data
                    && flags & 1 != 0
                {
                    unix = Some(from_unix(i32::from_le_bytes([a, b, c, d])));
                }
            }
            _ => {}
        }
    }
    (unix, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_round_trip() {
        for (y, mo, d, h) in [
            (1980, 1, 1, 12),
            (2024, 7, 1, 12),
            (2024, 12, 31, 23),
            (2107, 12, 30, 0),
        ] {
            let dos = DateTime::from_date_and_time(y, mo, d, h, 34, 56).unwrap();
            let back = to_dos(from_dos(dos)).unwrap();
            assert_eq!(
                (back.datepart(), back.timepart()),
                (dos.datepart(), dos.timepart())
            );
        }
        assert!(to_dos(0).is_none());
    }

    #[test]
    fn extra_fields() {
        assert_eq!(from_unix(0), 116_444_736_000_000_000);
        let mut ntfs = vec![0x0A, 0, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0];
        for t in [5u64, 6, 7] {
            ntfs.extend(t.to_le_bytes());
        }
        let unix = [0x55, 0x54, 5, 0, 1, 1, 0, 0, 0];
        assert_eq!(from_extra(&ntfs), (Some(5), Some(7)));
        assert_eq!(from_extra(&unix), (Some(from_unix(1)), None));
        assert_eq!(
            from_extra(&[&unix[..], &[1, 2, 0, 0], &ntfs].concat()),
            (Some(5), Some(7))
        );
        assert_eq!(from_extra(&[0x55, 0x54, 200, 0, 1]), (None, None));
        assert_eq!(from_extra(&[]), (None, None));
    }
}
