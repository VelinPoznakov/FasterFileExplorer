//! What a file is, in words people use, and the picture that goes with it. Derived from the extension only.
use crate::pictures::Pic;
use fx_core::Entry;
use fx_core::i18n::{msg, tr, trf};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Picture, name of the kind, extensions.
type Row = (Pic, &'static str, &'static str);

const TABLE: &[Row] = &[
    // Pictures
    (
        Pic::Image,
        msg("Image"),
        "png jpg jpeg jpe jfif gif bmp dib webp tif tiff heic heif avif jxl qoi pcx ppm pgm pbm pnm tga dds hdr exr",
    ),
    (
        Pic::Image,
        msg("Raw photo"),
        "raw cr2 cr3 crw nef nrw arw srf sr2 dng orf rw2 raf pef srw x3f erf kdc mrw 3fr iiq",
    ),
    (Pic::Image, msg("Vector image"), "svg svgz eps wmf emf cdr"),
    (Pic::Image, msg("Icon"), "ico cur ani icns"),
    (Pic::Image, msg("Photoshop image"), "psd psb"),
    (Pic::Image, msg("Illustrator drawing"), "ai"),
    (
        Pic::Image,
        msg("Drawing"),
        "xcf kra clip sketch fig xd afphoto afdesign drawio vsd vsdx dwg dxf",
    ),
    // Video and sound
    (
        Pic::Video,
        msg("Video"),
        "mp4 m4v mkv avi mov wmv webm flv f4v mpg mpeg mpe m2v m2ts vob ogv 3gp 3g2 asf rm rmvb divx mxf",
    ),
    (
        Pic::Video,
        msg("Video project"),
        "prproj veg aep kdenlive drp",
    ),
    (Pic::Text, msg("Subtitles"), "srt vtt ass ssa sub"),
    (
        Pic::Audio,
        msg("Audio"),
        "mp3 wav flac aac ogg oga opus m4a m4b wma aif aiff aifc ape alac amr ac3 dts mka wv",
    ),
    (Pic::Audio, msg("Music notes"), "mid midi musicxml mscz"),
    (Pic::Audio, msg("Playlist"), "m3u m3u8 pls cue wpl xspf"),
    // Documents
    (Pic::Pdf, msg("PDF document"), "pdf"),
    (
        Pic::Document,
        msg("Document"),
        "doc docx docm dot dotx dotm odt ott rtf pages wps wpd hwp hwpx abw",
    ),
    (
        Pic::Sheet,
        msg("Spreadsheet"),
        "xls xlsx xlsm xlsb xlt xltx xltm ods ots numbers",
    ),
    (Pic::Sheet, msg("Table"), "csv tsv"),
    (
        Pic::Slides,
        msg("Presentation"),
        "ppt pptx pptm pps ppsx pot potx odp otp key",
    ),
    (
        Pic::Document,
        msg("E-book"),
        "epub mobi azw azw3 fb2 lit cbr cbz djvu djv",
    ),
    (Pic::Document, msg("Printable document"), "xps oxps ps"),
    (Pic::Document, msg("Notebook"), "one onepkg onetoc2"),
    (
        Pic::Document,
        msg("Publication"),
        "pub indd idml qxd sla afpub",
    ),
    (Pic::Text, msg("Text"), "txt text nfo me 1st"),
    (Pic::Text, msg("Markdown"), "md markdown mdx"),
    (
        Pic::Text,
        msg("Formatted text"),
        "rst adoc asciidoc org tex bib",
    ),
    (Pic::Text, msg("Log"), "log etl evtx"),
    // E-mail, calendar, contacts
    (Pic::Mail, msg("E-mail"), "eml msg emlx"),
    (Pic::Mail, msg("Mailbox"), "pst ost mbox"),
    (Pic::Mail, msg("Calendar entry"), "ics"),
    (Pic::Mail, msg("Contact"), "vcf"),
    // Archives and disks
    (Pic::Archive, msg("Zip archive"), "zip zipx"),
    (Pic::Archive, msg("7-Zip archive"), "7z"),
    (Pic::Archive, msg("RAR archive"), "rar"),
    (
        Pic::Archive,
        msg("Archive"),
        "tar gz tgz bz2 tbz tbz2 xz txz zst tzst lz lz4 lzma lzh br cab arj ace z",
    ),
    (
        Pic::Archive,
        msg("Package"),
        "jar war ear apk aab ipa deb rpm nupkg vsix crx xpi whl gem snap flatpak",
    ),
    (
        Pic::Disk,
        msg("Disc image"),
        "iso img bin nrg mdf mds dmg udf",
    ),
    (
        Pic::Disk,
        msg("Virtual disk"),
        "vhd vhdx vdi vmdk qcow2 wim esd",
    ),
    // Programs
    (Pic::App, msg("Application"), "exe com scr appimage"),
    (
        Pic::App,
        msg("Installer"),
        "msi msix msixbundle appx appxbundle msp msu",
    ),
    (Pic::App, msg("Shortcut"), "lnk pif appref-ms"),
    (Pic::App, msg("Control panel item"), "cpl msc"),
    (
        Pic::Config,
        msg("System file"),
        "dll sys drv ocx mui cat ax tlb efi",
    ),
    (Pic::Web, msg("Web link"), "url website webloc"),
    (Pic::Web, msg("Web page"), "html htm xhtml mht mhtml shtml"),
    (Pic::Web, msg("Torrent"), "torrent"),
    // Settings and data
    (
        Pic::Config,
        msg("Settings"),
        "json jsonc json5 yaml yml toml ini cfg conf config env properties inf reg plist editorconfig gitignore gitattributes gitmodules dockerignore npmrc admx",
    ),
    (Pic::Config, msg("Lock file"), "lock"),
    (
        Pic::Data,
        msg("Database"),
        "db db3 sqlite sqlite3 mdb accdb mdf ldf ndf dbf frm ibd fdb realm bak",
    ),
    (
        Pic::Data,
        msg("Data"),
        "dat ndjson jsonl parquet avro arrow feather orc hdf5 h5 npy npz mat rds sav pkl pickle",
    ),
    (
        Pic::Data,
        msg("Map data"),
        "gpx kml kmz shp geojson mbtiles",
    ),
    (
        Pic::Lock,
        msg("Certificate"),
        "cer crt der pem p7b p7c p12 pfx csr crl",
    ),
    (
        Pic::Lock,
        msg("Key"),
        "ppk asc gpg pgp sig keystore jks kdbx kdb",
    ),
    (
        Pic::Font,
        msg("Font"),
        "ttf otf ttc otc woff woff2 fon fnt pfb pfm eot",
    ),
    (
        Pic::File,
        msg("Temporary file"),
        "tmp temp part crdownload partial",
    ),
    (Pic::File, msg("Checksum"), "md5 sha1 sha256 sha512 sfv"),
    (
        Pic::File,
        msg("3D model"),
        "stl obj fbx blend 3ds dae gltf glb step stp iges igs 3mf ply max ma mb skp",
    ),
    // Source code
    (Pic::Code, msg("Rust source"), "rs"),
    (Pic::Code, msg("C source"), "c h"),
    (
        Pic::Code,
        msg("C++ source"),
        "cc cpp cxx hh hpp hxx inl ipp",
    ),
    (Pic::Code, msg("C# source"), "cs csx"),
    (Pic::Code, msg("Visual Basic source"), "vb vbs bas cls frx"),
    (Pic::Code, msg("F# source"), "fs fsx fsi"),
    (Pic::Code, msg("Java source"), "java"),
    (Pic::Code, msg("Kotlin source"), "kt kts"),
    (Pic::Code, msg("Scala source"), "scala sbt"),
    (Pic::Code, msg("Groovy source"), "groovy gradle"),
    (Pic::Code, msg("Go source"), "go"),
    (Pic::Code, msg("Python source"), "py pyw pyi pyx"),
    (Pic::Code, msg("Jupyter notebook"), "ipynb"),
    (Pic::Code, msg("Ruby source"), "rb erb rake"),
    (Pic::Code, msg("PHP source"), "php phtml"),
    (Pic::Code, msg("Perl source"), "pl pm"),
    (Pic::Code, msg("Lua source"), "lua"),
    (Pic::Code, msg("R source"), "r rmd"),
    (Pic::Code, msg("Julia source"), "jl"),
    (Pic::Code, msg("Swift source"), "swift"),
    (Pic::Code, msg("Objective-C source"), "m mm"),
    (Pic::Code, msg("Dart source"), "dart"),
    (Pic::Code, msg("Elixir source"), "ex exs"),
    (Pic::Code, msg("Erlang source"), "erl hrl"),
    (Pic::Code, msg("Haskell source"), "hs lhs"),
    (Pic::Code, msg("Clojure source"), "clj cljs cljc edn"),
    (Pic::Code, msg("Lisp source"), "lisp el scm rkt"),
    (Pic::Code, msg("OCaml source"), "ml mli"),
    (Pic::Code, msg("Nim source"), "nim"),
    (Pic::Code, msg("Zig source"), "zig"),
    (Pic::Code, msg("D source"), "d"),
    (Pic::Code, msg("Pascal source"), "pas dpr"),
    (Pic::Code, msg("Assembler source"), "asm s"),
    (Pic::Code, msg("JavaScript"), "js mjs cjs jsx"),
    (Pic::Code, msg("TypeScript"), "ts mts cts tsx"),
    (Pic::Code, msg("Web component"), "vue svelte astro"),
    (Pic::Code, msg("Style sheet"), "css scss sass less styl"),
    (Pic::Code, msg("XML document"), "xml xsd xsl xslt xaml resx"),
    (Pic::Code, msg("SQL script"), "sql"),
    (
        Pic::Code,
        msg("Interface definition"),
        "graphql gql proto thrift",
    ),
    (Pic::Code, msg("PowerShell script"), "ps1 psm1 psd1"),
    (Pic::Code, msg("Batch file"), "bat cmd"),
    (
        Pic::Code,
        msg("Script"),
        "sh bash zsh fish wsf ahk applescript awk",
    ),
    (
        Pic::Code,
        msg("Shader"),
        "glsl hlsl wgsl vert frag comp geom",
    ),
    (Pic::Code, msg("Difference"), "diff patch"),
    (
        Pic::Code,
        msg("Project"),
        "sln slnx csproj vbproj fsproj vcxproj sqlproj props targets xcodeproj cmake make mk mak tf hcl dockerfile",
    ),
];

static KINDS: LazyLock<HashMap<&str, (Pic, &'static str)>> = LazyLock::new(|| {
    let rows = TABLE.iter();
    rows.flat_map(|(pic, name, list)| list.split(' ').map(move |ext| (ext, (*pic, *name))))
        .collect()
});

/// Extension without dot, any case.
fn find(ext: &str) -> Option<(Pic, &'static str)> {
    // On the stack: this runs for every file that comes into view.
    let mut buf = [0u8; 16];
    let buf = buf.get_mut(..ext.len())?;
    buf.copy_from_slice(ext.as_bytes());
    buf.make_ascii_lowercase();
    KINDS.get(std::str::from_utf8(buf).ok()?).copied()
}

/// Programs are likely to rely on this extension.
pub fn is_known(ext: &str) -> bool {
    find(ext).is_some()
}

pub fn picture(ext: &str) -> Pic {
    find(ext).map_or(Pic::File, |(pic, _)| pic)
}

/// "Spreadsheet", "Folder", "XYZ file".
pub fn name(ext: &str, is_dir: bool) -> String {
    if is_dir {
        return tr("Folder").into();
    }
    match find(ext) {
        Some((_, name)) => tr(name).into(),
        None if ext.is_empty() => tr("File").into(),
        None => trf("{ext} file", &[("ext", &ext.to_uppercase())]),
    }
}

/// The same for an item of a list. What a Mac shows as one file is not called a folder there.
pub fn of(entry: &Entry) -> String {
    if !entry.is_package() {
        return name(entry.ext(), entry.is_dir());
    }
    match entry.ext().eq_ignore_ascii_case("app") {
        true => tr("Application").into(),
        false => tr("Package").into(),
    }
}

/// The file brings its own picture: programs and what starts them, and pictures that are icons.
pub fn has_own_icon(ext: &str) -> bool {
    const OWN: &[&str] = if cfg!(target_os = "macos") {
        &[
            "app",
            "photoslibrary",
            "prefpane",
            "saver",
            "workflow",
            "icns",
            "ico",
        ]
    } else {
        &["exe", "lnk", "ico", "cur", "scr", "msc"]
    };
    OWN.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// The same for an item of a list. Folders never do, except those that are shown as one file on macOS.
pub fn brings_icon(entry: &Entry) -> bool {
    (!entry.is_dir() || entry.is_package()) && has_own_icon(entry.ext())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_names() {
        for (ext, wanted) in [
            ("xlsx", "Spreadsheet"),
            ("DOCX", "Document"),
            ("pdf", "PDF document"),
            ("zip", "Zip archive"),
            ("Rs", "Rust source"),
            ("cr3", "Raw photo"),
            ("xyz", "XYZ file"),
            ("вид", "ВИД file"),
            ("", "File"),
            (
                "averyveryverylongextension",
                "AVERYVERYVERYLONGEXTENSION file",
            ),
        ] {
            assert_eq!(name(ext, false), wanted, "{ext}");
        }
        assert_eq!(name("zip", true), "Folder");
    }

    #[test]
    fn pictures() {
        for (ext, pic) in [
            ("JPG", Pic::Image),
            ("mkv", Pic::Video),
            ("ods", Pic::Sheet),
            ("odp", Pic::Slides),
            ("eml", Pic::Mail),
            ("sqlite", Pic::Data),
            ("iso", Pic::Disk),
            ("pfx", Pic::Lock),
            ("epub", Pic::Document),
            ("woff2", Pic::Font),
            ("nothing", Pic::File),
        ] {
            assert_eq!(picture(ext), pic, "{ext}");
        }
    }

    #[test]
    fn table_is_well_formed() {
        for (_, name, list) in TABLE {
            assert!(!name.is_empty() && !list.contains("  "), "{name}");
            for ext in list.split(' ') {
                assert!(
                    !ext.is_empty() && ext.len() <= 16 && *ext == ext.to_lowercase(),
                    "{ext}"
                );
            }
        }
        // Everything the rest of the program knows as a picture, song... has a name of its own here.
        use fx_core::FileKind;
        for ext in [
            "png", "mp4", "mp3", "pdf", "docx", "zip", "rs", "exe", "ttf",
        ] {
            assert_ne!(FileKind::from_ext(ext), FileKind::Other);
            assert!(find(ext).is_some(), "{ext}");
        }
    }
}
