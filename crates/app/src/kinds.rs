//! What a file is, in words people use, and the picture that goes with it. Derived from the extension only.
use crate::pictures::Pic;
use std::collections::HashMap;
use std::sync::LazyLock;

/// Picture, name of the kind, extensions.
type Row = (Pic, &'static str, &'static str);

const TABLE: &[Row] = &[
    // Pictures
    (
        Pic::Image,
        "Image",
        "png jpg jpeg jpe jfif gif bmp dib webp tif tiff heic heif avif jxl qoi pcx ppm pgm pbm pnm tga dds hdr exr",
    ),
    (
        Pic::Image,
        "Raw photo",
        "raw cr2 cr3 crw nef nrw arw srf sr2 dng orf rw2 raf pef srw x3f erf kdc mrw 3fr iiq",
    ),
    (Pic::Image, "Vector image", "svg svgz eps wmf emf cdr"),
    (Pic::Image, "Icon", "ico cur ani icns"),
    (Pic::Image, "Photoshop image", "psd psb"),
    (Pic::Image, "Illustrator drawing", "ai"),
    (
        Pic::Image,
        "Drawing",
        "xcf kra clip sketch fig xd afphoto afdesign drawio vsd vsdx dwg dxf",
    ),
    // Video and sound
    (
        Pic::Video,
        "Video",
        "mp4 m4v mkv avi mov wmv webm flv f4v mpg mpeg mpe m2v m2ts vob ogv 3gp 3g2 asf rm rmvb divx mxf",
    ),
    (Pic::Video, "Video project", "prproj veg aep kdenlive drp"),
    (Pic::Text, "Subtitles", "srt vtt ass ssa sub"),
    (
        Pic::Audio,
        "Audio",
        "mp3 wav flac aac ogg oga opus m4a m4b wma aif aiff aifc ape alac amr ac3 dts mka wv",
    ),
    (Pic::Audio, "Music notes", "mid midi musicxml mscz"),
    (Pic::Audio, "Playlist", "m3u m3u8 pls cue wpl xspf"),
    // Documents
    (Pic::Pdf, "PDF document", "pdf"),
    (
        Pic::Document,
        "Document",
        "doc docx docm dot dotx dotm odt ott rtf pages wps wpd hwp hwpx abw",
    ),
    (
        Pic::Sheet,
        "Spreadsheet",
        "xls xlsx xlsm xlsb xlt xltx xltm ods ots numbers",
    ),
    (Pic::Sheet, "Table", "csv tsv"),
    (
        Pic::Slides,
        "Presentation",
        "ppt pptx pptm pps ppsx pot potx odp otp key",
    ),
    (
        Pic::Document,
        "E-book",
        "epub mobi azw azw3 fb2 lit cbr cbz djvu djv",
    ),
    (Pic::Document, "Printable document", "xps oxps ps"),
    (Pic::Document, "Notebook", "one onepkg onetoc2"),
    (Pic::Document, "Publication", "pub indd idml qxd sla afpub"),
    (Pic::Text, "Text", "txt text nfo me 1st"),
    (Pic::Text, "Markdown", "md markdown mdx"),
    (Pic::Text, "Formatted text", "rst adoc asciidoc org tex bib"),
    (Pic::Text, "Log", "log etl evtx"),
    // E-mail, calendar, contacts
    (Pic::Mail, "E-mail", "eml msg emlx"),
    (Pic::Mail, "Mailbox", "pst ost mbox"),
    (Pic::Mail, "Calendar entry", "ics"),
    (Pic::Mail, "Contact", "vcf"),
    // Archives and disks
    (Pic::Archive, "Zip archive", "zip zipx"),
    (Pic::Archive, "7-Zip archive", "7z"),
    (Pic::Archive, "RAR archive", "rar"),
    (
        Pic::Archive,
        "Archive",
        "tar gz tgz bz2 tbz tbz2 xz txz zst tzst lz lz4 lzma lzh br cab arj ace z",
    ),
    (
        Pic::Archive,
        "Package",
        "jar war ear apk aab ipa deb rpm nupkg vsix crx xpi whl gem snap flatpak",
    ),
    (Pic::Disk, "Disc image", "iso img bin nrg mdf mds dmg udf"),
    (Pic::Disk, "Virtual disk", "vhd vhdx vdi vmdk qcow2 wim esd"),
    // Programs
    (Pic::App, "Application", "exe com scr appimage"),
    (
        Pic::App,
        "Installer",
        "msi msix msixbundle appx appxbundle msp msu",
    ),
    (Pic::App, "Shortcut", "lnk pif appref-ms"),
    (Pic::App, "Control panel item", "cpl msc"),
    (
        Pic::Config,
        "System file",
        "dll sys drv ocx mui cat ax tlb efi",
    ),
    (Pic::Web, "Web link", "url website webloc"),
    (Pic::Web, "Web page", "html htm xhtml mht mhtml shtml"),
    (Pic::Web, "Torrent", "torrent"),
    // Settings and data
    (
        Pic::Config,
        "Settings",
        "json jsonc json5 yaml yml toml ini cfg conf config env properties inf reg plist editorconfig gitignore gitattributes gitmodules dockerignore npmrc admx",
    ),
    (Pic::Config, "Lock file", "lock"),
    (
        Pic::Data,
        "Database",
        "db db3 sqlite sqlite3 mdb accdb mdf ldf ndf dbf frm ibd fdb realm bak",
    ),
    (
        Pic::Data,
        "Data",
        "dat ndjson jsonl parquet avro arrow feather orc hdf5 h5 npy npz mat rds sav pkl pickle",
    ),
    (Pic::Data, "Map data", "gpx kml kmz shp geojson mbtiles"),
    (
        Pic::Lock,
        "Certificate",
        "cer crt der pem p7b p7c p12 pfx csr crl",
    ),
    (
        Pic::Lock,
        "Key",
        "ppk asc gpg pgp sig keystore jks kdbx kdb",
    ),
    (
        Pic::Font,
        "Font",
        "ttf otf ttc otc woff woff2 fon fnt pfb pfm eot",
    ),
    (
        Pic::File,
        "Temporary file",
        "tmp temp part crdownload partial",
    ),
    (Pic::File, "Checksum", "md5 sha1 sha256 sha512 sfv"),
    (
        Pic::File,
        "3D model",
        "stl obj fbx blend 3ds dae gltf glb step stp iges igs 3mf ply max ma mb skp",
    ),
    // Source code
    (Pic::Code, "Rust source", "rs"),
    (Pic::Code, "C source", "c h"),
    (Pic::Code, "C++ source", "cc cpp cxx hh hpp hxx inl ipp"),
    (Pic::Code, "C# source", "cs csx"),
    (Pic::Code, "Visual Basic source", "vb vbs bas cls frx"),
    (Pic::Code, "F# source", "fs fsx fsi"),
    (Pic::Code, "Java source", "java"),
    (Pic::Code, "Kotlin source", "kt kts"),
    (Pic::Code, "Scala source", "scala sbt"),
    (Pic::Code, "Groovy source", "groovy gradle"),
    (Pic::Code, "Go source", "go"),
    (Pic::Code, "Python source", "py pyw pyi pyx"),
    (Pic::Code, "Jupyter notebook", "ipynb"),
    (Pic::Code, "Ruby source", "rb erb rake"),
    (Pic::Code, "PHP source", "php phtml"),
    (Pic::Code, "Perl source", "pl pm"),
    (Pic::Code, "Lua source", "lua"),
    (Pic::Code, "R source", "r rmd"),
    (Pic::Code, "Julia source", "jl"),
    (Pic::Code, "Swift source", "swift"),
    (Pic::Code, "Objective-C source", "m mm"),
    (Pic::Code, "Dart source", "dart"),
    (Pic::Code, "Elixir source", "ex exs"),
    (Pic::Code, "Erlang source", "erl hrl"),
    (Pic::Code, "Haskell source", "hs lhs"),
    (Pic::Code, "Clojure source", "clj cljs cljc edn"),
    (Pic::Code, "Lisp source", "lisp el scm rkt"),
    (Pic::Code, "OCaml source", "ml mli"),
    (Pic::Code, "Nim source", "nim"),
    (Pic::Code, "Zig source", "zig"),
    (Pic::Code, "D source", "d"),
    (Pic::Code, "Pascal source", "pas dpr"),
    (Pic::Code, "Assembler source", "asm s"),
    (Pic::Code, "JavaScript", "js mjs cjs jsx"),
    (Pic::Code, "TypeScript", "ts mts cts tsx"),
    (Pic::Code, "Web component", "vue svelte astro"),
    (Pic::Code, "Style sheet", "css scss sass less styl"),
    (Pic::Code, "XML document", "xml xsd xsl xslt xaml resx"),
    (Pic::Code, "SQL script", "sql"),
    (
        Pic::Code,
        "Interface definition",
        "graphql gql proto thrift",
    ),
    (Pic::Code, "PowerShell script", "ps1 psm1 psd1"),
    (Pic::Code, "Batch file", "bat cmd"),
    (
        Pic::Code,
        "Script",
        "sh bash zsh fish wsf ahk applescript awk",
    ),
    (Pic::Code, "Shader", "glsl hlsl wgsl vert frag comp geom"),
    (Pic::Code, "Difference", "diff patch"),
    (
        Pic::Code,
        "Project",
        "sln slnx csproj vbproj fsproj vcxproj sqlproj props targets xcodeproj cmake make mk mak tf hcl dockerfile",
    ),
];

static KINDS: LazyLock<HashMap<&str, (Pic, &str)>> = LazyLock::new(|| {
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

pub fn picture(ext: &str) -> Pic {
    find(ext).map_or(Pic::File, |(pic, _)| pic)
}

/// "Spreadsheet", "Folder", "XYZ file".
pub fn name(ext: &str, is_dir: bool) -> String {
    if is_dir {
        return "Folder".into();
    }
    match find(ext) {
        Some((_, name)) => name.into(),
        None if ext.is_empty() => "File".into(),
        None => format!("{} file", ext.to_uppercase()),
    }
}

/// The file brings its own picture: programs and what starts them, and pictures that are icons.
pub fn has_own_icon(ext: &str) -> bool {
    ["exe", "lnk", "ico", "cur", "url", "scr", "msc"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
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
