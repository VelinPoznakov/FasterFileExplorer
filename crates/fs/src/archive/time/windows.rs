use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use zip::DateTime;

/// DOS times are local, by the rules of the time zone in effect at that date. 0 if invalid.
pub(in crate::archive) fn from_dos(time: DateTime) -> u64 {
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
pub(in crate::archive) fn to_dos(ticks: u64) -> Option<DateTime> {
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
}
