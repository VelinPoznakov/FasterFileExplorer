use crate::entry::*;

/// "0 bytes", "1 byte", "1.23 KB", "12.3 MB", "123 GB": 3 significant digits, 1024-based, like Explorer.
/// Digits that do not fit are cut off, never rounded up, and 1000 units already switch to the next one ("0.97 MB").
pub fn size(bytes: u64) -> String {
    match bytes {
        1 => return "1 byte".into(),
        0..1024 => return format!("{bytes} bytes"),
        _ => {}
    }
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut unit = 0;
    while unit + 1 < UNITS.len() && bytes >> (10 * (unit + 1)) >= 1000 {
        unit += 1;
    }
    let hundredths = (u128::from(bytes) * 100) >> (10 * (unit + 1));
    let (whole, frac) = (hundredths / 100, hundredths % 100);
    let name = UNITS[unit];
    match whole {
        0..10 => format!("{whole}.{frac:02} {name}"),
        10..100 => format!("{whole}.{} {name}", frac / 10),
        _ => format!("{whole} {name}"),
    }
}

/// Details-view style: whole KB rounded up with thousands separators ("1,234 KB"); 0 -> "0 KB".
pub fn size_kb(bytes: u64) -> String {
    format!("{} KB", count(bytes.div_ceil(1024)))
}

/// "1,234,567"
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Remaining time: "5 seconds", "2 minutes", "1 hour 5 minutes".
pub fn duration(secs: u64) -> String {
    fn unit(n: u64, name: &str) -> String {
        format!("{n} {name}{}", if n == 1 { "" } else { "s" })
    }
    fn pair(big: u64, big_name: &str, small: u64, small_name: &str) -> String {
        if small == 0 {
            unit(big, big_name)
        } else {
            format!("{} {}", unit(big, big_name), unit(small, small_name))
        }
    }
    if secs < 60 {
        return unit(secs, "second");
    }
    let minutes = secs / 60 + u64::from(secs % 60 >= 30);
    if minutes < 60 {
        return unit(minutes, "minute");
    }
    if minutes < 24 * 60 {
        return pair(minutes / 60, "hour", minutes % 60, "minute");
    }
    pair(minutes / 1440, "day", minutes % 1440 / 60, "hour")
}

/// Attribute letters as shown in the Attributes column ("RHSA").
pub fn attributes(attrs: u32) -> String {
    const LETTERS: [(u32, char); 9] = [
        (ATTR_READONLY, 'R'),
        (ATTR_HIDDEN, 'H'),
        (ATTR_SYSTEM, 'S'),
        (ATTR_ARCHIVE, 'A'),
        (ATTR_REPARSE_POINT, 'L'),
        (ATTR_COMPRESSED, 'C'),
        (ATTR_OFFLINE, 'O'),
        (ATTR_ENCRYPTED, 'E'),
        (ATTR_PINNED, 'P'),
    ];
    LETTERS
        .iter()
        .filter(|(bit, _)| attrs & bit != 0)
        .map(|(_, c)| c)
        .collect()
}

/// FILETIME ticks for a UTC unix time in seconds.
pub const fn filetime_from_unix(secs: i64) -> u64 {
    ((secs + 11_644_473_600) as u64) * 10_000_000
}
/// Current time as FILETIME ticks.
pub fn now_filetime() -> u64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    filetime_from_unix(d.as_secs() as i64) + u64::from(d.subsec_nanos()) / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values were produced by StrFormatByteSizeEx (truncating), which Explorer itself uses.
    #[test]
    fn sizes_match_explorer() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (2, "2 bytes"),
            (1000, "1000 bytes"),
            (1023, "1023 bytes"),
            (1024, "1.00 KB"),
            (1025, "1.00 KB"),
            (10_239, "9.99 KB"),
            (10_240, "10.0 KB"),
            (102_399, "99.9 KB"),
            (102_400, "100 KB"),
            (1_023_999, "999 KB"),
            (1_024_000, "0.97 MB"),
            (1_047_552, "0.99 MB"),
            (1_048_575, "0.99 MB"),
            (1_048_576, "1.00 MB"),
            (2_097_151, "1.99 MB"),
            (10_485_759, "9.99 MB"),
            (104_857_599, "99.9 MB"),
            (1_048_575_999, "999 MB"),
            (1_073_741_823, "0.99 GB"),
            (1 << 30, "1.00 GB"),
            (1 << 40, "1.00 TB"),
            (1 << 50, "1.00 PB"),
            (1 << 60, "1.00 EB"),
            (u64::MAX, "15.9 EB"),
        ] {
            assert_eq!(size(bytes), text, "{bytes}");
        }
    }

    #[test]
    fn kb_and_counts() {
        assert_eq!(size_kb(0), "0 KB");
        assert_eq!(size_kb(1), "1 KB");
        assert_eq!(size_kb(1024), "1 KB");
        assert_eq!(size_kb(1025), "2 KB");
        assert_eq!(size_kb(1234 * 1024), "1,234 KB");
        assert_eq!(size_kb(u64::MAX), "18,014,398,509,481,984 KB");
        for (n, text) in [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (1_234_567, "1,234,567"),
            (123_456, "123,456"),
        ] {
            assert_eq!(count(n), text);
        }
    }

    #[test]
    fn durations() {
        for (secs, text) in [
            (0, "0 seconds"),
            (1, "1 second"),
            (59, "59 seconds"),
            (60, "1 minute"),
            (89, "1 minute"),
            (90, "2 minutes"),
            (3569, "59 minutes"),
            (3570, "1 hour"),
            (3600, "1 hour"),
            (3900, "1 hour 5 minutes"),
            (7260, "2 hours 1 minute"),
            (86_400, "1 day"),
            (97_200, "1 day 3 hours"),
        ] {
            assert_eq!(duration(secs), text, "{secs}");
        }
        assert!(duration(u64::MAX).contains("days"));
    }

    #[test]
    fn times_and_attributes() {
        assert_eq!(filetime_from_unix(0), 116_444_736_000_000_000);
        assert!(now_filetime() > filetime_from_unix(1_700_000_000));
        assert_eq!(
            attributes(ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE | ATTR_DIRECTORY),
            "RHSA"
        );
        assert_eq!(attributes(0), "");
    }
}
