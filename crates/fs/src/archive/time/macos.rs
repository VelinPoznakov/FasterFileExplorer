use zip::DateTime;

/// DOS times are local, by the rules of the time zone in effect at that date. 0 if invalid.
pub(in crate::archive) fn from_dos(time: DateTime) -> u64 {
    // SAFETY: zeroes are valid for all fields, the time zone name among them is a pointer.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    local.tm_year = i32::from(time.year()) - 1900;
    local.tm_mon = i32::from(time.month()) - 1;
    local.tm_mday = time.day().into();
    local.tm_hour = time.hour().into();
    local.tm_min = time.minute().into();
    local.tm_sec = time.second().into();
    // To be found out.
    local.tm_isdst = -1;
    let date = (local.tm_year, local.tm_mon, local.tm_mday);
    // SAFETY: a valid pointer to a complete structure.
    let seconds = unsafe { libc::mktime(&mut local) };
    // Impossible dates are carried over into the next month.
    if seconds < 0 || date != (local.tm_year, local.tm_mon, local.tm_mday) {
        return 0;
    }
    fx_core::format::filetime_from_unix(seconds)
}

/// `None` outside of 1980..=2107.
pub(in crate::archive) fn to_dos(ticks: u64) -> Option<DateTime> {
    let seconds = i64::try_from(ticks / 10_000_000).ok()? - 11_644_473_600;
    // SAFETY: as above for the zeroes; valid pointers to live locals.
    let local = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return None;
        }
        local
    };
    let byte = |v: libc::c_int| u8::try_from(v).ok();
    DateTime::from_date_and_time(
        u16::try_from(local.tm_year + 1900).ok()?,
        byte(local.tm_mon + 1)?,
        byte(local.tm_mday)?,
        byte(local.tm_hour)?,
        byte(local.tm_min)?,
        byte(local.tm_sec)?,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dos_times_are_local() {
        for (y, mo, d, h) in [(1980, 1, 1, 12), (2024, 7, 1, 12), (2107, 12, 30, 0)] {
            let dos = DateTime::from_date_and_time(y, mo, d, h, 34, 56).unwrap();
            let ticks = from_dos(dos);
            let seconds = (ticks / 10_000_000) as i64 - 11_644_473_600;
            // SAFETY: valid pointers to live locals.
            let local = unsafe {
                let mut local: libc::tm = std::mem::zeroed();
                assert!(!libc::localtime_r(&seconds, &mut local).is_null());
                local
            };
            assert_eq!(
                (local.tm_year, local.tm_mon, local.tm_mday, local.tm_hour),
                (y as i32 - 1900, mo as i32 - 1, d as i32, h as i32)
            );
            assert_eq!((local.tm_min, local.tm_sec), (34, 56));
            let back = to_dos(ticks).unwrap();
            assert_eq!(
                (back.datepart(), back.timepart()),
                (dos.datepart(), dos.timepart())
            );
        }
        assert!(to_dos(0).is_none() && to_dos(u64::MAX).is_none());
    }
}
