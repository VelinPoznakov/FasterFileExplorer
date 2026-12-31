use std::sync::OnceLock;
use windows::Win32::Globalization::{
    GetACP, GetLocaleInfoEx, GetOEMCP, IsDBCSLeadByteEx, LOCALE_IDEFAULTANSICODEPAGE,
    LOCALE_IDEFAULTCODEPAGE, LOCALE_RETURN_NUMBER, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
    MultiByteToWideChar,
};
use windows::core::PCWSTR;

pub(crate) struct CodePage {
    id: u32,
    /// First bytes of two-byte characters.
    lead: [bool; 256],
}

/// The ANSI code page of the system: text files from the time before Unicode.
pub(crate) fn ansi() -> &'static CodePage {
    static PAGE: OnceLock<CodePage> = OnceLock::new();
    // SAFETY: no preconditions.
    PAGE.get_or_init(|| legacy_page(unsafe { GetACP() }, LOCALE_IDEFAULTANSICODEPAGE, 1252))
}

/// The OEM (DOS) code page of the system: names in old .zip files.
pub(crate) fn oem() -> &'static CodePage {
    static PAGE: OnceLock<CodePage> = OnceLock::new();
    // SAFETY: no preconditions.
    PAGE.get_or_init(|| legacy_page(unsafe { GetOEMCP() }, LOCALE_IDEFAULTCODEPAGE, 437))
}

/// `system`, unless "Beta: use Unicode UTF-8" is on. Old files still have the code page usual for the user's language.
fn legacy_page(system: u32, locale_info: u32, last_resort: u32) -> CodePage {
    const UTF8: u32 = 65001;
    if system != UTF8 {
        return CodePage::new(system);
    }
    let mut page = [0u16; 2];
    // SAFETY: with LOCALE_RETURN_NUMBER a DWORD is written, which is two UTF-16 units; null = user locale.
    let written = unsafe {
        GetLocaleInfoEx(
            PCWSTR::null(),
            locale_info | LOCALE_RETURN_NUMBER,
            Some(&mut page),
        )
    };
    let id = u32::from(page[0]) | u32::from(page[1]) << 16;
    CodePage::new(if written == 0 || matches!(id, 0 | 1 | UTF8) {
        last_resort
    } else {
        id
    })
}

impl CodePage {
    pub fn new(id: u32) -> Self {
        // SAFETY: no preconditions.
        let lead = std::array::from_fn(|b| unsafe { IsDBCSLeadByteEx(id, b as u8) }.is_ok());
        Self { id, lead }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Length of `bytes` without a two-byte character cut off at the end.
    pub fn complete_len(&self, bytes: &[u8]) -> usize {
        // Second bytes start at 0x40, so after anything lower a new character begins.
        let mut at = bytes.iter().rposition(|&b| b < 0x40).map_or(0, |i| i + 1);
        while at < bytes.len() {
            let len = if self.lead[usize::from(bytes[at])] {
                2
            } else {
                1
            };
            if at + len > bytes.len() {
                return at;
            }
            at += len;
        }
        bytes.len()
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        // No supported code page yields more UTF-16 units than bytes.
        let mut units = vec![0u16; bytes.len()];
        // SAFETY: plain buffers, the lengths are passed along.
        let len = unsafe {
            MultiByteToWideChar(
                self.id,
                MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                bytes,
                Some(&mut units),
            )
        };
        match usize::try_from(len) {
            Ok(len) if len > 0 => String::from_utf16_lossy(&units[..len.min(units.len())]),
            _ => bytes.iter().map(|&b| char::from(b)).collect(),
        }
    }
}
