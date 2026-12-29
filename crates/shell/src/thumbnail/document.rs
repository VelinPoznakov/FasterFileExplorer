//! Office documents are .zip archives. Some contain a small picture of their first page, made by the program that saved
//! them; only that is shown.
use std::fs::File;
use std::io::{BufReader, Read};
use zip::ZipArchive;

const TYPES: [&str; 22] = [
    "docx", "docm", "dotx", "dotm", "xlsx", "xlsm", "xltx", "xltm", "pptx", "pptm", "ppsx", "ppsm",
    "potx", "potm", "vsdx", "odt", "ott", "ods", "ots", "odp", "otp", "odg",
];
/// Microsoft Office also writes .wmf and .emf there. Those are programs rather than pictures, and not touched.
const PLACES: [&str; 4] = [
    "docProps/thumbnail.jpeg",
    "docProps/thumbnail.jpg",
    "docProps/thumbnail.png",
    "Thumbnails/thumbnail.png",
];
const MAX_THUMBNAIL: u64 = 8 << 20;
const MAX_ITEMS: usize = 20_000;

pub fn is_document(ext: &str) -> bool {
    TYPES.iter().any(|t| t.eq_ignore_ascii_case(ext))
}

/// The picture file in the document.
pub fn thumbnail(file: File) -> Option<Vec<u8>> {
    let mut archive = ZipArchive::new(BufReader::new(file)).ok()?;
    if archive.len() > MAX_ITEMS {
        return None;
    }
    let at = PLACES
        .iter()
        .find_map(|name| archive.index_for_name(name))?;
    let item = archive.by_index(at).ok()?;
    let mut data = Vec::new();
    item.take(MAX_THUMBNAIL + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= MAX_THUMBNAIL).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbnail::{is_supported, load};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use zip::write::SimpleFileOptions;

    fn document(dir: &Path, name: &str, items: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, data) in items {
            zip.start_file(*name, SimpleFileOptions::DEFAULT).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn picture(format: image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(200, 100, image::Rgb([250, 0, 0]))
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn only_their_own_picture_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let load =
            |path: &Path| load(path, 64, &|| false).map(|i| (i.width, i.height, i.rgba[0] > 200));
        let jpeg = picture(image::ImageFormat::Jpeg);
        let png = picture(image::ImageFormat::Png);
        let body = ("word/document.xml", &b"<w/>"[..]);
        for (name, place, data) in [
            ("a.docx", "docProps/thumbnail.jpeg", &jpeg),
            ("b.PPTX", "docProps/thumbnail.png", &png),
            ("c.odt", "Thumbnails/thumbnail.png", &png),
        ] {
            assert_eq!(
                load(&document(dir.path(), name, &[body, (place, data)])),
                Some((64, 32, true)),
                "{name}"
            );
        }
        assert_eq!(load(&document(dir.path(), "none.docx", &[body])), None);
        // Neither other kinds of pictures nor other places.
        let wmf = ("docProps/thumbnail.wmf", &b"\xD7\xCD\xC6\x9A"[..]);
        let other = ("word/media/image1.png", &png[..]);
        assert_eq!(
            load(&document(dir.path(), "other.xlsx", &[wmf, other])),
            None
        );
        assert_eq!(
            load(&document(
                dir.path(),
                "bad.docx",
                &[("docProps/thumbnail.png", b"not a picture")]
            )),
            None
        );
        // Much larger than any such picture, and well compressed.
        let bomb = vec![0; MAX_THUMBNAIL as usize + 1];
        assert_eq!(
            load(&document(
                dir.path(),
                "bomb.docx",
                &[("docProps/thumbnail.png", &bomb)]
            )),
            None
        );
        for (name, data) in [
            ("empty.docx", &b""[..]),
            ("text.docx", b"text"),
            ("old.docx", b"\xD0\xCF\x11\xE0"),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, data).unwrap();
            assert_eq!(load(&path), None);
        }
        let good = std::fs::read(dir.path().join("a.docx")).unwrap();
        for len in (0..good.len()).step_by(97) {
            std::fs::write(dir.path().join("cut.docx"), &good[..len]).unwrap();
            assert_eq!(load(&dir.path().join("cut.docx")), None);
        }
        assert!(is_supported("DOCX") && !is_supported("doc") && !is_supported("zip"));
    }
}
