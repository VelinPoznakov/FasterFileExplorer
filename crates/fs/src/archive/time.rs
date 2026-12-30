//! Conversions between FILETIME ticks (UTC) and the time stamps found in .zip files.
#[cfg_attr(windows, path = "time/windows.rs")]
#[cfg_attr(target_os = "macos", path = "time/macos.rs")]
mod system;

pub(super) use system::{from_dos, to_dos};

/// 1601-01-01 to 1970-01-01 in 100 ns units.
const UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// Seconds since 1970 for the "extended timestamp", which has room for the years up to 2038.
#[cfg(target_os = "macos")]
pub(super) fn to_unix(ticks: u64) -> Option<u32> {
    let seconds = (i64::try_from(ticks).ok()? - UNIX_EPOCH).div_euclid(10_000_000);
    i32::try_from(seconds).ok()?.try_into().ok()
}

pub(super) fn from_unix(seconds: i32) -> u64 {
    (UNIX_EPOCH + i64::from(seconds) * 10_000_000) as u64
}

/// Exact UTC times (modified, created) from the extra data of a central directory record. The NTFS field has both, the
/// "extended timestamp" only the first one. The programs of macOS write an older field, which is read there only.
pub(super) fn from_extra(mut extra: &[u8]) -> (Option<u64>, Option<u64>) {
    const NTFS: u16 = 0x000A;
    const EXTENDED: u16 = 0x5455;
    const OLD_UNIX: u16 = 0x5855;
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
            // Accessed, then modified.
            OLD_UNIX if cfg!(target_os = "macos") => {
                if let [_, _, _, _, a, b, c, d, ..] = *data {
                    unix.get_or_insert(from_unix(i32::from_le_bytes([a, b, c, d])));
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
        let old = [0x55, 0x58, 8, 0, 9, 0, 0, 0, 1, 0, 0, 0];
        let expected = cfg!(target_os = "macos").then(|| from_unix(1));
        assert_eq!(from_extra(&old), (expected, None));
        assert_eq!(from_extra(&[0x55, 0x54, 200, 0, 1]), (None, None));
        assert_eq!(from_extra(&[]), (None, None));
    }
}
