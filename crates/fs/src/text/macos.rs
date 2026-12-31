use crate::mac;
use std::sync::OnceLock;

pub(crate) struct CodePage {
    id: u32,
    encoding: Option<u32>,
    /// First bytes of two-byte characters.
    lead: [bool; 256],
    /// The characters of code pages that have one byte for each.
    single: Option<Box<[char; 256]>>,
}

/// The ANSI code page usual for the user's language: text files from the time before Unicode. They come from Windows
/// more often than from an old Mac.
pub(crate) fn ansi() -> &'static CodePage {
    static PAGE: OnceLock<CodePage> = OnceLock::new();
    PAGE.get_or_init(|| CodePage::new(legacy_pages(&language()).0))
}

/// The OEM (DOS) code page usual for the user's language: names in old .zip files.
pub(crate) fn oem() -> &'static CodePage {
    static PAGE: OnceLock<CodePage> = OnceLock::new();
    PAGE.get_or_init(|| CodePage::new(legacy_pages(&language()).1))
}

fn language() -> String {
    mac::preferred_language().unwrap_or_default()
}

/// The ANSI and OEM code pages that Windows has for a language such as "bg-BG".
fn legacy_pages(language: &str) -> (u32, u32) {
    let is_traditional = ["Hant", "TW", "HK", "MO"]
        .iter()
        .any(|part| language.split('-').skip(1).any(|p| p == *part));
    match language.split('-').next().unwrap_or_default() {
        "be" | "bg" | "kk" | "ky" | "mk" | "mn" | "ru" | "tg" | "uk" => (1251, 866),
        "sr" if !language.contains("Latn") => (1251, 855),
        "bs" | "cs" | "hr" | "hu" | "pl" | "ro" | "sk" | "sl" | "sq" | "sr" => (1250, 852),
        "el" => (1253, 737),
        "az" | "tr" => (1254, 857),
        "he" => (1255, 862),
        "ar" | "fa" | "ur" => (1256, 864),
        "et" | "lt" | "lv" => (1257, 775),
        "vi" => (1258, 1258),
        "th" => (874, 874),
        "ja" => (932, 932),
        "ko" => (949, 949),
        "zh" if is_traditional => (950, 950),
        "zh" => (936, 936),
        "" | "en" => (1252, 437),
        _ => (1252, 850),
    }
}

impl CodePage {
    pub fn new(id: u32) -> Self {
        let encoding = mac::encoding_of(id);
        let lead = std::array::from_fn(|b| match id {
            932 => matches!(b, 0x81..=0x9F | 0xE0..=0xFC),
            936 | 949 | 950 => matches!(b, 0x81..=0xFE),
            _ => false,
        });
        let mut page = Self {
            id,
            encoding,
            lead,
            single: None,
        };
        if !lead.contains(&true) {
            page.single = Some(Box::new(std::array::from_fn(|b| {
                page.character(&[b as u8])
            })));
        }
        page
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Length of `bytes` without a two-byte character cut off at the end.
    pub fn complete_len(&self, bytes: &[u8]) -> usize {
        // Second bytes start at 0x40, so after anything lower a new character begins.
        let mut at = bytes.iter().rposition(|&b| b < 0x40).map_or(0, |i| i + 1);
        while at < bytes.len() {
            let len = self.len_of_first(&bytes[at..]);
            if at + len > bytes.len() {
                return at;
            }
            at += len;
        }
        bytes.len()
    }

    fn len_of_first(&self, bytes: &[u8]) -> usize {
        1 + usize::from(self.lead[usize::from(bytes[0])])
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        if let Some(single) = &self.single {
            return bytes.iter().map(|&b| single[usize::from(b)]).collect();
        }
        let whole = self.encoding.and_then(|e| mac::decode(bytes, e));
        whole.unwrap_or_else(|| {
            // Something in it is damaged; the rest is still readable.
            let mut out = String::with_capacity(bytes.len());
            let mut rest = bytes;
            while !rest.is_empty() {
                let (first, more) = rest.split_at(self.len_of_first(rest).min(rest.len()));
                out.push(self.character(first));
                rest = more;
            }
            out
        })
    }

    fn character(&self, bytes: &[u8]) -> char {
        if let [b @ 0..0x80] = bytes {
            return char::from(*b);
        }
        self.encoding
            .and_then(|e| mac::decode(bytes, e)?.chars().next())
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_is_known_to_the_system() {
        for language in [
            "bg-BG",
            "sr-RS",
            "sr-Latn-RS",
            "cs-CZ",
            "el-GR",
            "tr-TR",
            "he-IL",
            "ar-EG",
            "lt-LT",
            "vi-VN",
            "th-TH",
            "ja-JP",
            "ko-KR",
            "zh-Hant-TW",
            "zh-Hans-CN",
            "en-US",
            "de-DE",
            "",
        ] {
            let (ansi, oem) = legacy_pages(language);
            for page in [ansi, oem] {
                assert!(CodePage::new(page).encoding.is_some(), "{language}: {page}");
            }
        }
        assert_eq!(legacy_pages("zh-Hant-TW"), (950, 950));
        assert_eq!(legacy_pages("zh-Hans-CN"), (936, 936));
    }

    #[test]
    fn damaged_text_keeps_the_rest() {
        let japanese = CodePage::new(932);
        assert_eq!(
            japanese.decode(b"a\x93\xFA\xFF\xFFb\x93"),
            "a日\u{FFFD}\u{FFFD}b\u{FFFD}"
        );
    }
}
