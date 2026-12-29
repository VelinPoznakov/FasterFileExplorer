use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Broad category of a file, derived from its extension only (no I/O).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FileKind {
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Archive,
    Code,
    Executable,
    Font,
    Shortcut,
    Other,
}

const MAX_EXT: usize = 16;

const EXTENSIONS: [(FileKind, &str); 9] = [
    (
        FileKind::Image,
        "png jpg jpeg jpe jfif gif bmp dib webp tif tiff ico cur svg svgz heic heif avif jxl raw cr2 cr3 nef arw dng orf \
         rw2 raf psd xcf ai eps tga dds hdr exr qoi pcx ppm pgm pbm pnm wmf emf",
    ),
    (
        FileKind::Video,
        "mp4 m4v mkv avi mov wmv webm flv f4v mpg mpeg mpe m2v m2ts mts vob ogv 3gp 3g2 asf rm rmvb divx",
    ),
    (
        FileKind::Audio,
        "mp3 wav flac aac ogg oga opus m4a m4b wma aif aiff aifc mid midi ape alac amr ac3 dts mka wv",
    ),
    (
        FileKind::Document,
        "txt md markdown rst pdf doc docx docm dot dotx rtf odt ott xls xlsx xlsm xlsb xlt xltx ods ots csv tsv ppt \
         pptx pptm pps ppsx pot potx odp otp epub mobi azw azw3 fb2 djvu djv xps oxps tex log one pages numbers key msg \
         eml ics vcf nfo wps",
    ),
    (
        FileKind::Archive,
        "zip zipx 7z rar tar gz tgz bz2 tbz tbz2 xz txz zst tzst lz lz4 lzma lzh br cab arj ace z iso img vhd vhdx wim jar \
         war apk deb rpm dmg",
    ),
    (
        FileKind::Code,
        "rs c h cc cpp cxx hh hpp hxx inl cs fs fsx vb java kt kts scala groovy gradle go py pyw pyi ipynb rb php pl pm lua \
         r jl swift m mm dart ex exs erl hrl hs clj cljs lisp el ml mli nim zig d pas dpr asm s js mjs cjs jsx ts mts cts \
         tsx vue svelte astro html htm xhtml css scss sass less json jsonc json5 ndjson xml xsd xsl xslt xaml yaml yml toml \
         ini cfg conf config env properties sql graphql gql proto sh bash zsh fish ps1 psm1 psd1 bat cmd reg vbs wsf ahk \
         cmake make mk mak dockerfile tf hcl sln csproj vbproj fsproj vcxproj props targets glsl hlsl wgsl vert frag comp \
         diff patch lock gitignore gitattributes editorconfig",
    ),
    (
        FileKind::Executable,
        "exe msi msix msixbundle appx appxbundle com scr dll sys ocx cpl drv msc msp msu",
    ),
    (FileKind::Font, "ttf otf ttc otc woff woff2 fon fnt pfb pfm"),
    (FileKind::Shortcut, "lnk url website pif appref-ms"),
];

/// Text formats that are not `Code`.
const TEXT_EXTENSIONS: &str = "txt md markdown rst log csv tsv tex nfo srt vtt ass ssa sub m3u m3u8 cue svg eml ics vcf url inf";

static KINDS: LazyLock<HashMap<&str, FileKind>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for (kind, list) in EXTENSIONS {
        for ext in list.split_whitespace() {
            // First listing wins: `mts` is far more often TypeScript for developers, but a camcorder clip for everyone else.
            map.entry(ext).or_insert(kind);
        }
    }
    map
});

/// Run `f` on the lower-cased extension without allocating. Anything over-long or non-ASCII is in none of our tables.
fn with_lower<R>(ext: &str, f: impl FnOnce(&str) -> R) -> Option<R> {
    let mut buf = [0u8; MAX_EXT];
    let buf = buf.get_mut(..ext.len())?;
    buf.copy_from_slice(ext.as_bytes());
    buf.make_ascii_lowercase();
    std::str::from_utf8(buf).ok().map(f)
}

impl FileKind {
    pub const ALL: [Self; 11] = [
        Self::Folder,
        Self::Image,
        Self::Video,
        Self::Audio,
        Self::Document,
        Self::Archive,
        Self::Code,
        Self::Executable,
        Self::Font,
        Self::Shortcut,
        Self::Other,
    ];

    /// `ext` without dot, any case.
    pub fn from_ext(ext: &str) -> Self {
        with_lower(ext, |e| KINDS.get(e).copied())
            .flatten()
            .unwrap_or(Self::Other)
    }
    pub fn of(entry: &crate::Entry) -> Self {
        if entry.is_dir() {
            Self::Folder
        } else {
            Self::from_ext(entry.ext())
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Folder => "Folder",
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Document => "Document",
            Self::Archive => "Archive",
            Self::Code => "Code",
            Self::Executable => "Executable",
            Self::Font => "Font",
            Self::Shortcut => "Shortcut",
            Self::Other => "Other",
        }
    }
    /// Has a plain-text preview worth showing (code, txt, md, log, json, ...).
    pub fn is_texty(ext: &str) -> bool {
        Self::from_ext(ext) == Self::Code
            || with_lower(ext, |e| TEXT_EXTENSIONS.split(' ').any(|t| t == e)).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Entry;
    use crate::entry::ATTR_DIRECTORY;

    #[test]
    fn kinds() {
        for (ext, kind) in [
            ("png", FileKind::Image),
            ("JPG", FileKind::Image),
            ("Mp4", FileKind::Video),
            ("flac", FileKind::Audio),
            ("pdf", FileKind::Document),
            ("ZIP", FileKind::Archive),
            ("rs", FileKind::Code),
            ("exe", FileKind::Executable),
            ("ttf", FileKind::Font),
            ("lnk", FileKind::Shortcut),
            ("", FileKind::Other),
            ("xyz", FileKind::Other),
            ("пдф", FileKind::Other),
            ("averyveryverylongextension", FileKind::Other),
        ] {
            assert_eq!(FileKind::from_ext(ext), kind, "{ext}");
        }
        assert_eq!(
            FileKind::of(&Entry::new("a.png".as_ref(), ATTR_DIRECTORY, 0, 0, 0)),
            FileKind::Folder
        );
        assert_eq!(
            FileKind::of(&Entry::new("a.png".as_ref(), 0, 0, 0, 0)),
            FileKind::Image
        );
    }

    #[test]
    fn tables_are_well_formed() {
        for (_, list) in EXTENSIONS {
            for ext in list.split_whitespace() {
                assert!(
                    ext.len() <= MAX_EXT && !ext.bytes().any(|b| b.is_ascii_uppercase()),
                    "{ext}"
                );
            }
        }
        assert!(FileKind::ALL.iter().all(|k| !k.label().is_empty()));
    }

    #[test]
    fn texty() {
        for ext in ["txt", "MD", "log", "json", "rs", "ini", "csv"] {
            assert!(FileKind::is_texty(ext), "{ext}");
        }
        for ext in ["", "png", "exe", "docx", "pdf", "zip", "вб"] {
            assert!(!FileKind::is_texty(ext), "{ext}");
        }
    }
}
