//! The fonts of the UI. All system fonts are mapped into memory, not read: their pages are shared with every other program
//! and loaded only when touched.
use super::icons;
use eframe::egui::{
    self, FallbackRequest, FontData, FontDefinitions, FontFamily, FontId, FontInsert, FontProvider,
    FontTweak, epaint::text::VariationCoords,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

/// The files of each system.
#[cfg_attr(windows, path = "fonts/windows.rs")]
#[cfg_attr(target_os = "macos", path = "fonts/macos.rs")]
mod system;

use system::{FALLBACKS, ICONS, MONOSPACE, TEXT, folder};

const MEDIUM: &str = "medium";

/// Heavier cut of the UI font, for headings and active items.
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

/// A font installed with the system; each file is mapped once per process.
fn system_font(file: &'static str) -> Option<&'static [u8]> {
    type Mapped = HashMap<&'static str, Option<&'static [u8]>>;
    static MAPPED: Mutex<Option<Mapped>> = Mutex::new(None);
    let mut mapped = MAPPED.lock();
    *mapped
        .get_or_insert_default()
        .entry(file)
        .or_insert_with(|| fx_fs::map::map_static(&folder()?.join(file)))
}

fn first_of(files: &[&'static str]) -> Option<FontData> {
    files
        .iter()
        .find_map(|f| system_font(f))
        .map(FontData::from_static)
}

fn weight(value: f32) -> FontTweak {
    FontTweak {
        coords: VariationCoords::new([(b"wght", value)]),
        ..Default::default()
    }
}

fn definitions() -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let family = defs.families.get(&FontFamily::Proportional);
    let base = family.cloned().unwrap_or_default();
    let mut medium = base.clone();
    if let Some(regular) = first_of(&TEXT) {
        // The variable font contains every weight; the static one ignores the coordinate.
        let heavier = regular.clone().tweak(weight(600.0));
        defs.font_data.insert("ui-medium".into(), Arc::new(heavier));
        defs.font_data.insert("ui".into(), Arc::new(regular));
        let list = defs.families.entry(FontFamily::Proportional).or_default();
        list.insert(0, "ui".into());
        medium.insert(0, "ui-medium".into());
    }
    let name = FontFamily::Name(MEDIUM.into());
    defs.families.insert(name, medium);
    if let Some(mono) = first_of(&MONOSPACE) {
        // The default instance of a variable font may be heavier than normal text.
        let mono = mono.tweak(weight(400.0));
        defs.font_data.insert("mono".into(), Arc::new(mono));
        let list = defs.families.entry(FontFamily::Monospace).or_default();
        list.insert(0, "mono".into());
    }
    let mut icon_family = base;
    let icon_font = first_of(&ICONS);
    icons::set_available(icon_font.is_some());
    if let Some(font) = icon_font {
        defs.font_data.insert("icons".into(), Arc::new(font));
        icon_family.insert(0, "icons".into());
    }
    let name = FontFamily::Name(icons::FAMILY.into());
    defs.families.insert(name, icon_family);
    defs
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
    ctx.set_font_providers(providers());
}

/// Fonts for characters the UI font lacks: file and the scripts it is meant for.
type Script = (&'static str, fn(u32) -> bool);

/// First the font made for the script of the character, then all the others. egui asks them in turn, checks whether the
/// answer really has the character, and adds the font to the running font set at once: nothing has to be laid out again
/// and no frame is drawn with a half-replaced set.
fn providers() -> Vec<Arc<dyn FontProvider>> {
    let make = |by_script: bool| {
        FALLBACKS.into_iter().map(move |(file, covers)| {
            Arc::new(Fallback {
                file,
                covers,
                by_script,
            }) as Arc<dyn FontProvider>
        })
    };
    make(true).chain(make(false)).collect()
}

struct Fallback {
    file: &'static str,
    covers: fn(u32) -> bool,
    by_script: bool,
}

impl FontProvider for Fallback {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        if (self.covers)(u32::from(c)) != self.by_script {
            return None;
        }
        let data = FontData::from_static(system_font(self.file)?);
        Some(FontInsert::new(self.file, data, Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::epaint::text::{Fonts, TextOptions};

    /// Fallback fonts used for a text, after checking that every character can be drawn in both text families.
    fn used_for(text: &str) -> Vec<String> {
        let mut fonts =
            Fonts::new(TextOptions::default(), definitions()).with_font_providers(providers());
        for font in [FontId::proportional(13.0), medium(13.0)] {
            for c in text.chars() {
                assert!(fonts.has_glyph(&font, c), "{c:?} in {text}");
            }
        }
        let mut names: Vec<_> = fonts
            .discovered_fonts()
            .iter()
            .map(|f| f.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    #[test]
    fn european_scripts_need_no_fallback() {
        let texts = [
            "Déjà vu Ærø ßtraße ő ł",
            "Щастлива Нова година ЇҐЎ",
            "Καλημέρα κόσμε",
            "…–€№",
        ];
        for text in texts {
            assert_eq!(used_for(text), [""; 0], "{text}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn each_script_loads_only_its_own_font() {
        for (text, font) in [
            ("🎉😀", "seguiemj.ttf"),
            ("資料日本", "msyh.ttc"),
            ("ひらがなカタカナ", "YuGothR.ttc"),
            ("한국어", "malgun.ttf"),
            ("العربية", "segoeui.ttf"),
            ("שלום", "segoeui.ttf"),
            ("ไทย", "LeelawUI.ttf"),
            ("हिन्दी", "Nirmala.ttc"),
        ] {
            // Not every edition of Windows has all of them.
            if system_font(font).is_some() {
                assert_eq!(used_for(text), [font], "{text}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn other_scripts_have_fonts() {
        for text in [
            "資料日本",
            "ひらがなカタカナ",
            "한국어",
            "العربية",
            "שלום",
            "ไทย",
            "हिन्दी",
        ] {
            assert!(used_for(text).len() <= 2, "{text}");
        }
    }

    #[test]
    fn unknown_characters_end_quietly() {
        let mut fonts =
            Fonts::new(TextOptions::default(), definitions()).with_font_providers(providers());
        assert!(!fonts.has_glyph(&FontId::proportional(13.0), '\u{E0FFF}'));
        assert!(fonts.discovered_fonts().is_empty());
    }
}
