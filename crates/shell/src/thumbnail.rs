//! Thumbnails of files. Pictures are decoded by ourselves, videos and PDF documents in a process of their own (`helper`).
//! Neither Windows' thumbnail service nor any shell extension is involved: that service is shared by the whole system, and
//! a jam in it slows down every program.
mod document;

use crate::helper::Outcome;
use crate::images::Image;
use fx_core::entry::{ATTR_OFFLINE, ATTR_RECALL_ON_DATA_ACCESS, ATTR_RECALL_ON_OPEN};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage, imageops};
use parking_lot::{Condvar, Mutex};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Cursor, Read, Seek};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;
use zune_core::bytestream::ZCursor;

/// Pictures larger than this are not worth the time and memory (a decoded pixel takes three to eight bytes).
const MAX_MEMORY: u64 = 400 << 20;
const MAX_SIDE: u32 = 40_000;
const MAX_FILE: u64 = 500 << 20;
/// Up to this size a file is read at once, so that it is open only for a moment.
const READ_AT_ONCE: u64 = 48 << 20;

/// The previews that cameras store with their pictures are 160 pixels wide, and at the beginning of the file. From a stick or
/// a server, reading the rest takes much longer than everything else.
const LARGEST_PREVIEW: u32 = 160;
const BEGINNING: u64 = 128 << 10;

/// Types that may have a thumbnail on this computer, by extension (any case).
pub fn is_supported(ext: &str) -> bool {
    is_picture(ext) || document::is_document(ext) || crate::helper::supports(ext)
}

fn is_picture(ext: &str) -> bool {
    const TYPES: [&str; 13] = [
        "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "webp", "ico", "tif", "tiff",
        "apng",
    ];
    TYPES.iter().any(|t| t.eq_ignore_ascii_case(ext))
}

/// Picture fitted into `px` x `px`, never enlarged. `stopped` is asked between the steps.
pub fn load(path: &Path, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    match try_load(path, px, stopped) {
        Outcome::Done(image) => image,
        Outcome::Later => None,
    }
}

/// Like `load`, but tells when it may be worth trying again.
pub(crate) fn try_load(path: &Path, px: u32, stopped: &dyn Fn() -> bool) -> Outcome {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !is_supported(ext) || px == 0 {
        return Outcome::Done(None);
    }
    let path = crate::util::disk_path(path);
    if is_picture(ext) || document::is_document(ext) {
        return Outcome::Done(decode_file(&path, ext, px, stopped));
    }
    match open(&path) {
        Some((file, _)) => crate::helper::preview(&path, file, px, stopped),
        None => Outcome::Done(None),
    }
}

/// Pictures, and documents that contain one.
fn decode_file(path: &Path, ext: &str, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    let (mut file, size) = open(path)?;
    if document::is_document(ext) {
        let data = document::thumbnail(file)?;
        return if stopped() {
            None
        } else {
            from_memory(&data, px, stopped)
        };
    }
    if size > MAX_FILE {
        return None;
    }
    if size > READ_AT_ONCE {
        return decode(BufReader::<File>::with_capacity(1 << 20, file), px, stopped);
    }
    let mut data = Vec::with_capacity(size as usize + 1);
    if px <= LARGEST_PREVIEW && size > 2 * BEGINNING {
        file.by_ref().take(BEGINNING).read_to_end(&mut data).ok()?;
        if let Some(image) = from_beginning(&data, px) {
            return Some(image);
        }
    }
    file.by_ref()
        .take(READ_AT_ONCE + 1 - data.len() as u64)
        .read_to_end(&mut data)
        .ok()?;
    drop(file);
    if stopped() {
        return None;
    }
    from_memory(&data, px, stopped)
}

/// Any supported picture.
pub(crate) fn from_memory(data: &[u8], px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    match reduced_jpeg(data, px, stopped) {
        Reduced::Picture(image) => Some(image),
        Reduced::Stopped => None,
        Reduced::NotPossible => decode(Cursor::new(data), px, stopped),
    }
}

/// The preview in the first part of a JPEG file, if it is good enough.
fn from_beginning(data: &[u8], px: u32) -> Option<Image> {
    let decoder = headers(data)?;
    let (width, height) = decoder.dimensions()?;
    let shape = (width as u32, height as u32);
    let exif = decoder.exif()?;
    let small = embedded(exif, shape.0, shape.1, px)?;
    let orientation = Orientation::from_exif_chunk(exif).unwrap_or(Orientation::NoTransforms);
    Some(finish(small, shape, orientation, px))
}

/// Everything in front of the picture itself.
fn headers(data: &[u8]) -> Option<zune_jpeg::JpegDecoder<ZCursor<&[u8]>>> {
    if !data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return None;
    }
    let options = zune_core::options::DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().ok()?;
    Some(decoder)
}

enum Reduced {
    Picture(Image),
    Stopped,
    /// Another kind of file, or something unusual that is left to `decode`.
    NotPossible,
}

/// Large JPEG pictures, decoded at a half, a quarter or an eighth of their size right away: that leaves out most of the
/// computation.
fn reduced_jpeg(data: &[u8], px: u32, stopped: &dyn Fn() -> bool) -> Reduced {
    use zune_core::colorspace::ColorSpace;
    let Some(mut decoder) = headers(data) else {
        return Reduced::NotPossible;
    };
    let (Some((width, height)), Some(colors)) = (decoder.dimensions(), decoder.input_colorspace())
    else {
        return Reduced::NotPossible;
    };
    // Printing colours need a conversion of their own.
    if !matches!(
        colors,
        ColorSpace::YCbCr | ColorSpace::RGB | ColorSpace::Luma
    ) {
        return Reduced::NotPossible;
    }
    let Some(scale) = scale_for(width.max(height), px as usize) else {
        return Reduced::NotPossible;
    };
    let exif = decoder.exif().cloned().unwrap_or_default();
    // The size of what a progressive picture needs in between, whatever the scale: two bytes per sample.
    let memory = width as u64 * height as u64 * 6;
    if memory > MAX_MEMORY {
        return Reduced::NotPossible;
    }
    let small = embedded(&exif, width as u32, height as u32, px);
    let picture = if let Some(small) = small {
        small
    } else {
        let Some(_memory) = MEMORY.take(memory, stopped) else {
            return Reduced::Stopped;
        };
        let gray = colors == ColorSpace::Luma;
        let output = if gray {
            ColorSpace::Luma
        } else {
            ColorSpace::RGB
        };
        decoder.set_options(decoder.options().jpeg_set_out_colorspace(output));
        let size = decoder.scaled_dimensions(scale);
        let (Some((w, h)), Some(bytes)) = (size, decoder.scaled_output_buffer_size(scale)) else {
            return Reduced::NotPossible;
        };
        let mut pixels = vec![0; bytes];
        if decoder.decode_scaled_into(scale, &mut pixels).is_err() {
            return Reduced::NotPossible;
        }
        let (w, h) = (w as u32, h as u32);
        let picture = if gray {
            image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8)
        } else {
            image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8)
        };
        let Some(picture) = picture else {
            return Reduced::NotPossible;
        };
        picture
    };
    if stopped() {
        return Reduced::Stopped;
    }
    let orientation = Orientation::from_exif_chunk(&exif).unwrap_or(Orientation::NoTransforms);
    Reduced::Picture(finish(
        picture,
        (width as u32, height as u32),
        orientation,
        px,
    ))
}

/// The smallest scale that leaves enough for a good reduction to `px`; `None` = full size.
fn scale_for(largest: usize, px: usize) -> Option<zune_core::options::JpegScale> {
    use zune_core::options::JpegScale::{Eighth, Half, Quarter};
    [(Eighth, 8), (Quarter, 4), (Half, 2)]
        .into_iter()
        .find(|(_, divisor)| largest / divisor >= px + px / 2)
        .map(|(scale, _)| scale)
}

/// What all threads that decode at the same time may take together.
static MEMORY: Memory = Memory {
    taken: Mutex::new(0),
    given_back: Condvar::new(),
};

struct Memory {
    taken: Mutex<u64>,
    given_back: Condvar,
}

struct Taken<'a>(&'a Memory, u64);

impl Memory {
    /// Waits until there is enough, which is always the case if nobody else has any. `None` = stopped.
    fn take(&self, bytes: u64, stopped: &dyn Fn() -> bool) -> Option<Taken<'_>> {
        let mut taken = self.taken.lock();
        while *taken > 0 && *taken + bytes > MAX_MEMORY {
            self.given_back
                .wait_for(&mut taken, Duration::from_millis(50));
            if stopped() {
                return None;
            }
        }
        if stopped() {
            return None;
        }
        *taken += bytes;
        Some(Taken(self, bytes))
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        *self.0.taken.lock() -= self.1;
        self.0.given_back.notify_all();
    }
}

/// `shape`: width and height of the picture itself, as `picture` may be a reduced version with rounded sides.
pub(crate) fn finish(
    picture: DynamicImage,
    shape: (u32, u32),
    orientation: Orientation,
    px: u32,
) -> Image {
    let mut picture = DynamicImage::ImageRgba8(shrink(picture, shape, px));
    picture.apply_orientation(orientation);
    let picture = picture.into_rgba8();
    Image {
        width: picture.width(),
        height: picture.height(),
        rgba: picture.into_raw(),
    }
}

/// The file and its size, unless reading it would download it from the cloud.
fn open(path: &Path) -> Option<(File, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let cloud = ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE;
    if !meta.is_file() || meta.file_attributes() & cloud != 0 {
        return None;
    }
    // Others may read, write, rename and delete the file all the while.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(0x7)
        .open(path)
        .ok()?;
    Some((file, meta.len()))
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_MEMORY);
    limits
}

fn decode(source: impl BufRead + Seek, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    let mut reader = ImageReader::new(source).with_guessed_format().ok()?;
    reader.limits(limits());
    reader.format()?;
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    // Decoders do not all respect the limits themselves.
    if decoder.total_bytes() > MAX_MEMORY || width == 0 || height == 0 {
        return None;
    }
    let exif = decoder.exif_metadata().ok().flatten();
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let small = exif.as_deref().and_then(|e| embedded(e, width, height, px));
    if stopped() {
        return None;
    }
    let _memory;
    let picture = match small {
        Some(small) => small,
        None => {
            _memory = MEMORY.take(decoder.total_bytes(), stopped)?;
            DynamicImage::from_decoder(decoder).ok()?
        }
    };
    if stopped() {
        return None;
    }
    Some(finish(picture, (width, height), orientation, px))
}

/// Fits a picture into `px` x `px`; the result has premultiplied alpha.
fn shrink(picture: DynamicImage, shape: (u32, u32), px: u32) -> RgbaImage {
    let (width, height) = (picture.width(), picture.height());
    let has_alpha = picture.color().has_alpha();
    let largest = width.max(height);
    let longer = u64::from(shape.0.max(shape.1).max(1));
    let fit = |side: u32, target: u32| {
        ((u64::from(side) * u64::from(target) + longer / 2) / longer).max(1) as u32
    };
    // Averaging whole blocks is fast, but coarse near 1:1. So it only does the greater part of the way.
    let twice = (largest / 2 > px * 2).then(|| (fit(shape.0, px * 2), fit(shape.1, px * 2)));
    let mut rgba = match twice {
        // In the original format, because converting all of a large picture takes longer than shrinking it.
        Some((w, h)) if !has_alpha => picture.thumbnail_exact(w, h).into_rgba8(),
        _ => picture.into_rgba8(),
    };
    if has_alpha {
        // Before scaling, or the colour of transparent pixels would bleed into the edges.
        premultiply(&mut rgba);
        if let Some((w, h)) = twice {
            rgba = imageops::thumbnail(&rgba, w, h);
        }
    }
    let target = if longer <= u64::from(px) {
        shape
    } else {
        (fit(shape.0, px), fit(shape.1, px))
    };
    if rgba.dimensions() == target {
        return rgba;
    }
    imageops::resize(&rgba, target.0, target.1, imageops::FilterType::Triangle)
}

fn premultiply(picture: &mut RgbaImage) {
    for p in picture.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        if a != 255 {
            for c in &mut p[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

/// The preview many cameras store with the picture, if it is large enough and shows the same section.
fn embedded(exif: &[u8], width: u32, height: u32, px: u32) -> Option<DynamicImage> {
    let data = Exif::new(exif)?.preview()?;
    let mut reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Jpeg);
    reader.limits(limits());
    let small = reader.decode().ok()?;
    let (w, h) = (small.width(), small.height());
    // Some are letterboxed to a fixed 4:3 frame.
    let ratio = (f64::from(w) * f64::from(height)) / (f64::from(h) * f64::from(width));
    (w.max(h) >= px && (0.98..1.02).contains(&ratio)).then_some(small)
}

/// Just enough of the EXIF (TIFF) structure to find the preview. Every access is checked: the data may be anything.
struct Exif<'a> {
    data: &'a [u8],
    little: bool,
}

impl<'a> Exif<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        let data = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
        let little = match data.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Some(Self { data, little })
    }
    fn u16(&self, at: usize) -> Option<u16> {
        let bytes = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let bytes = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }
    /// The JPEG file described by the second directory.
    fn preview(&self) -> Option<&'a [u8]> {
        let first = self.u32(4)? as usize;
        let entries = usize::from(self.u16(first)?);
        let second = self.u32(first.checked_add(2 + entries * 12)?)? as usize;
        if second == 0 {
            return None;
        }
        let (mut start, mut len) = (None, None);
        for i in 0..usize::from(self.u16(second)?) {
            let entry = second.checked_add(2 + i * 12)?;
            let value = self.u32(entry.checked_add(8)?)? as usize;
            match self.u16(entry)? {
                0x0201 => start = Some(value),
                0x0202 => len = Some(value),
                _ => {}
            }
        }
        let start = start?;
        self.data
            .get(start..start.checked_add(len?)?)
            .filter(|d| d.starts_with(&[0xFF, 0xD8]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::jpeg::JpegEncoder;
    use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage, Rgba};
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const RED: [u8; 3] = [220, 20, 20];
    const BLUE: [u8; 3] = [20, 20, 220];

    /// Left half red, right half blue.
    fn picture(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, _| Rgb(if x < w / 2 { RED } else { BLUE }))
    }

    fn always() -> impl Fn() -> bool {
        || false
    }

    fn near(image: &Image, x: u32, y: u32, color: [u8; 3]) -> bool {
        let at = ((y * image.width + x) * 4) as usize;
        image.rgba[at + 3] == 255
            && image.rgba[at..at + 3]
                .iter()
                .zip(color)
                .all(|(a, b)| a.abs_diff(b) < 30)
    }

    fn save(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        path
    }

    fn jpeg(picture: &RgbImage) -> Vec<u8> {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 90)
            .encode_image(picture)
            .unwrap();
        out
    }

    /// EXIF block with an orientation and optionally a preview, inserted behind the start marker of a JPEG file.
    fn with_exif(jpeg: &[u8], orientation: u16, preview: Option<&[u8]>, big: bool) -> Vec<u8> {
        let u16b = |v: u16| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32b = |v: u32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut tiff = if big {
            b"MM\0*".to_vec()
        } else {
            b"II*\0".to_vec()
        };
        tiff.extend(u32b(8));
        tiff.extend(u16b(1));
        tiff.extend([u16b(0x0112), u16b(3)].concat());
        tiff.extend(u32b(1));
        tiff.extend([u16b(orientation), [0; 2]].concat());
        tiff.extend(u32b(if preview.is_some() { 26 } else { 0 }));
        if let Some(preview) = preview {
            tiff.extend(u16b(2));
            for (tag, value) in [(0x0201, 26 + 2 + 24 + 4), (0x0202, preview.len() as u32)] {
                tiff.extend([u16b(tag), u16b(4)].concat());
                tiff.extend([u32b(1), u32b(value)].concat());
            }
            tiff.extend(u32b(0));
            tiff.extend(preview);
        }
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend((tiff.len() as u16 + 8).to_be_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out.extend(&jpeg[2..]);
        out
    }

    #[test]
    fn all_formats() {
        let dir = tempfile::tempdir().unwrap();
        for ext in ["png", "jpg", "gif", "bmp", "webp", "tiff", "ico"] {
            let (w, h) = if ext == "ico" { (256, 128) } else { (640, 320) };
            let path = dir.path().join(format!("p.{ext}"));
            let picture = DynamicImage::ImageRgb8(picture(w, h));
            // These encoders want an alpha channel.
            if ext == "ico" || ext == "webp" {
                DynamicImage::ImageRgba8(picture.into_rgba8())
            } else {
                picture
            }
            .save(&path)
            .unwrap();
            let image = load(&path, 96, &always()).unwrap_or_else(|| panic!("{ext}"));
            assert_eq!(
                (image.width, image.height, image.rgba.len()),
                (96, 48, 96 * 48 * 4),
                "{ext}"
            );
            assert!(
                near(&image, 10, 10, RED) && near(&image, 85, 40, BLUE),
                "{ext}"
            );
            // The contents decide, not the extension.
            let other = save(dir.path(), "renamed.png", &std::fs::read(&path).unwrap());
            assert!(
                load(&other, 96, &always()).is_some() || ext == "ico",
                "{ext} as png"
            );
        }
        let small = dir.path().join("small.png");
        picture(20, 10).save(&small).unwrap();
        assert_eq!(
            load(&small, 96, &always()).map(|i| (i.width, i.height)),
            Some((20, 10))
        );
        let thin = dir.path().join("thin.png");
        picture(2000, 2).save(&thin).unwrap();
        assert_eq!(
            load(&thin, 64, &always()).map(|i| (i.width, i.height)),
            Some((64, 1))
        );
    }

    #[test]
    fn alpha_is_premultiplied_without_fringes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        // Transparent green next to opaque red: no green may show up anywhere.
        RgbaImage::from_fn(400, 400, |x, _| {
            if x < 201 {
                Rgba([0, 255, 0, 0])
            } else {
                Rgba([255, 0, 0, 255])
            }
        })
        .save(&path)
        .unwrap();
        let image = load(&path, 50, &always()).unwrap();
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[1] == 0 && p[0] <= p[3])
        );
        assert_eq!(&image.rgba[..4], [0, 0, 0, 0]);
    }

    #[test]
    fn orientation_and_preview() {
        let dir = tempfile::tempdir().unwrap();
        let full = jpeg(&picture(800, 400));
        // Preview with swapped colours, to tell it from the real picture.
        let swapped = |w, h| {
            jpeg(&RgbImage::from_fn(w, h, |x, _| {
                Rgb(if x < w / 2 { BLUE } else { RED })
            }))
        };
        for big in [false, true] {
            // 6: turn right by 90 degrees; what was left is on top then.
            let path = save(dir.path(), "o.jpg", &with_exif(&full, 6, None, big));
            let image = load(&path, 100, &always()).unwrap();
            assert_eq!((image.width, image.height), (50, 100));
            assert!(near(&image, 25, 10, RED) && near(&image, 25, 90, BLUE));

            let path = save(
                dir.path(),
                "p.jpg",
                &with_exif(&full, 1, Some(&swapped(160, 80)), big),
            );
            assert!(
                near(&load(&path, 100, &always()).unwrap(), 5, 5, BLUE),
                "preview not used"
            );
            assert!(
                near(&load(&path, 200, &always()).unwrap(), 5, 5, RED),
                "too small preview used"
            );
            let path = save(
                dir.path(),
                "q.jpg",
                &with_exif(&full, 1, Some(&swapped(160, 120)), big),
            );
            assert!(
                near(&load(&path, 100, &always()).unwrap(), 5, 5, RED),
                "letterboxed preview used"
            );
        }
    }

    #[test]
    fn many_large_pictures_wait_for_each_other() {
        let memory = Memory {
            taken: Mutex::new(0),
            given_back: Condvar::new(),
        };
        let most = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let (memory, most) = (&memory, &most);
                scope.spawn(move || {
                    for round in 0..20 {
                        let bytes = (1 + (i + round) % 5) * MAX_MEMORY / 6;
                        let _mine = memory.take(bytes, &always()).unwrap();
                        most.fetch_max(*memory.taken.lock(), Ordering::Relaxed);
                        std::thread::sleep(Duration::from_micros(200));
                    }
                });
            }
        });
        assert!((MAX_MEMORY / 2..=MAX_MEMORY).contains(&most.into_inner()));
        assert_eq!(*memory.taken.lock(), 0);
        // More than there is can be had alone, and nobody waits after the end.
        let all = memory.take(MAX_MEMORY * 2, &always()).unwrap();
        let asked = Cell::new(0);
        let soon = || asked.replace(asked.get() + 1) > 1;
        assert!(memory.take(1, &soon).is_none());
        drop(all);
        assert!(memory.take(1, &always()).is_some());
    }

    #[test]
    fn a_preview_does_not_need_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let full = jpeg(&photo(2000, 1000));
        let preview = jpeg(&picture(160, 80));
        let mut data = with_exif(&full, 1, Some(&preview), false);
        assert!(data.len() as u64 > 2 * BEGINNING);
        let good = save(dir.path(), "good.jpg", &data);
        // Only what is not needed is damaged.
        data[BEGINNING as usize..].fill(0);
        let bad = save(dir.path(), "bad.jpg", &data);
        let expected = load(&good, 100, &always()).unwrap();
        let image = load(&bad, 100, &always()).unwrap();
        assert_eq!((image.width, image.height), (100, 50));
        assert!(near(&image, 5, 5, RED) && near(&image, 95, 5, BLUE));
        assert!(image.rgba == expected.rgba);
        // The preview is too small, or there is none: all of the file counts.
        let large = load(&good, 200, &always()).unwrap();
        assert!(!near(&large, 5, 5, RED));
        let plain = save(dir.path(), "plain.jpg", &full);
        let image = load(&plain, 100, &always()).unwrap();
        let whole = from_memory(&full, 100, &always()).unwrap();
        assert!(image.rgba == whole.rgba);
    }

    /// Icons and small pictures of a folder with photos: how many threads are worth it.
    #[test]
    #[ignore = "measurement"]
    fn speed_of_a_folder() {
        let photos: Vec<Vec<u8>> = (0..4)
            .map(|i| {
                let mut out = Vec::new();
                JpegEncoder::new_with_quality(&mut out, 92)
                    .encode_image(&photo(4000 + i, 3000))
                    .unwrap();
                out
            })
            .collect();
        for px in [96, 256] {
            for threads in [1, 2, 4, 6, 8, 12] {
                let next = std::sync::atomic::AtomicUsize::new(0);
                let start = std::time::Instant::now();
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            loop {
                                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if i >= 96 {
                                    break;
                                }
                                from_memory(&photos[i % 4], px, &always()).unwrap();
                            }
                        });
                    }
                });
                let time = start.elapsed().as_secs_f64();
                println!(
                    "{px} px, {threads:2} threads: {:5.0} pictures/s",
                    96.0 / time
                );
            }
        }
    }

    #[test]
    fn damaged_and_hostile_files() {
        let dir = tempfile::tempdir().unwrap();
        let good = with_exif(
            &jpeg(&picture(300, 200)),
            3,
            Some(&jpeg(&picture(150, 100))),
            true,
        );
        let mut random = 12345u32;
        for i in 0..300 {
            let mut bad = good.clone();
            for _ in 0..1 + i % 6 {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (random >> 8) as usize % bad.len().min(400);
                bad[at] = random as u8;
            }
            bad.truncate(bad.len() - i * 7);
            let path = save(dir.path(), "bad.jpg", &bad);
            // Any answer is fine, as long as there is one.
            let _ = std::panic::catch_unwind(|| load(&path, 64, &always())).expect("panic");
        }
        for (name, data) in [
            ("empty.png", &b""[..]),
            ("text.jpg", b"hello"),
            ("half.gif", b"GIF89a"),
        ] {
            assert!(load(&save(dir.path(), name, data), 64, &always()).is_none());
        }
        // A few bytes that claim to be 60000 x 60000 pixels.
        let mut bomb = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bomb)
            .write_image(&[0; 3], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        bomb[16..24].copy_from_slice(&[0, 0, 0xEA, 0x60, 0, 0, 0xEA, 0x60]);
        assert!(load(&save(dir.path(), "bomb.png", &bomb), 64, &always()).is_none());
    }

    /// Pictures of all kinds, and a document with a preview, with bytes changed at random. `FX_ROUNDS` = how many files,
    /// `FX_SEED` = where to begin.
    #[test]
    fn damaged_files_of_all_kinds() {
        let number = |name: &str, usual: u64| {
            let set = std::env::var(name).ok();
            set.and_then(|v| v.parse().ok()).unwrap_or(usual)
        };
        let see_through =
            image::RgbaImage::from_fn(90, 60, |x, y| Rgba([200, x as u8, y as u8, 99]));
        let see_through = DynamicImage::ImageRgba8(see_through);
        let solid = DynamicImage::ImageRgb8(picture(120, 80));
        let mut good: Vec<(&str, Vec<u8>)> = Vec::new();
        for (name, format) in [
            ("png", ImageFormat::Png),
            ("gif", ImageFormat::Gif),
            ("bmp", ImageFormat::Bmp),
            ("ico", ImageFormat::Ico),
            ("tif", ImageFormat::Tiff),
            ("webp", ImageFormat::WebP),
        ] {
            for picture in [&solid, &see_through] {
                let mut out = Cursor::new(Vec::new());
                // Pictures in icons always have transparency.
                let fits = format != ImageFormat::Ico || picture.color().has_alpha();
                if fits && picture.write_to(&mut out, format).is_ok() {
                    good.push((name, out.into_inner()));
                }
            }
        }
        let mut document = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::DEFAULT;
        document
            .start_file("docProps/thumbnail.jpeg", options)
            .unwrap();
        std::io::Write::write_all(&mut document, &jpeg(&picture(100, 100))).unwrap();
        good.push(("docx", document.finish().unwrap().into_inner()));
        let dir = tempfile::tempdir().unwrap();
        for (i, (ext, data)) in good.iter().enumerate() {
            let path = save(dir.path(), &format!("{i}.{ext}"), data);
            assert!(load(&path, 64, &always()).is_some(), "{ext} works");
        }
        let (mut slowest, mut shown) = ((Duration::ZERO, 0), 0);
        let first = number("FX_SEED", 1);
        for seed in first..first + number("FX_ROUNDS", 300) {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut roll = |sides: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 11) as usize % sides
            };
            let (ext, data) = &good[roll(good.len())];
            let mut bad = data.clone();
            for _ in 0..=roll(4) {
                // Mostly the header, where sizes and offsets are.
                let at = if roll(4) == 0 {
                    roll(bad.len())
                } else {
                    roll(bad.len().min(150))
                };
                match roll(6) {
                    0..=2 => bad[at] = roll(256) as u8,
                    3 | 4 => {
                        let value = [0u32, 0x7FFF, 0xFFFF, 0x7FFF_FFFF, u32::MAX][roll(5)];
                        let size = [2, 4][roll(2)].min(bad.len() - at);
                        bad[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]);
                    }
                    _ => bad.truncate(at.max(20)),
                }
            }
            if *ext == "png" {
                mend_checksums(&mut bad);
            }
            let path = save(dir.path(), &format!("bad.{ext}"), &bad);
            let begin = std::time::Instant::now();
            let result = std::panic::catch_unwind(|| load(&path, 64, &always()));
            let result = result.unwrap_or_else(|_| panic!("seed {seed}: a {ext} crashes"));
            slowest = slowest.max((begin.elapsed(), seed));
            if let Some(image) = result {
                shown += 1;
                assert!(image.width.max(image.height) <= 64, "seed {seed}");
                assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
            }
        }
        println!("slowest: {slowest:?}; {shown} shown");
        assert!(slowest.0 < Duration::from_secs(20), "{slowest:?}");
    }

    /// Otherwise nearly every change would be found by them, before anything interesting happens.
    fn mend_checksums(png: &mut [u8]) {
        let mut at = 8;
        while let Some(len) = png.get(at..at + 4) {
            let len = u32::from_be_bytes(len.try_into().unwrap()) as usize;
            let Some(end) = at.checked_add(8 + len).filter(|e| e + 4 <= png.len()) else {
                return;
            };
            let mut crc = u32::MAX;
            for byte in &png[at + 4..end] {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
                }
            }
            png[end..end + 4].copy_from_slice(&(!crc).to_be_bytes());
            at = end + 4;
        }
    }

    #[test]
    fn leaves_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.png");
        picture(300, 200).save(&path).unwrap();
        assert!(load(&path, 64, &|| true).is_none(), "not stopped");
        // Open for writing elsewhere, by somebody who shares everything.
        let writer = OpenOptions::new()
            .write(true)
            .share_mode(7)
            .open(&path)
            .unwrap();
        assert!(load(&path, 64, &always()).is_some());
        drop(writer);
        crate::launch::set_attributes(&path, 1, 0).unwrap();
        assert!(load(&path, 64, &always()).is_some());
        crate::launch::set_attributes(&path, 0, 1).unwrap();
        // Only in the cloud.
        // SAFETY: valid path.
        unsafe {
            use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
            SetFileAttributesW(&crate::util::verbatim(&path), FILE_ATTRIBUTE_OFFLINE).unwrap();
        }
        assert!(load(&path, 64, &always()).is_none());
        assert!(load(&dir.path().join("none.png"), 64, &always()).is_none());
        assert!(load(dir.path(), 64, &always()).is_none());
    }

    /// Something like a photo: soft shapes, some detail and some noise.
    fn photo(w: u32, h: u32) -> RgbImage {
        let mut noise = 1u32;
        RgbImage::from_fn(w, h, |x, y| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let wave =
                ((fx * 40.0).sin() * (fy * 31.0).cos() * 50.0) + ((x / 7 + y / 9) % 5) as f32 * 6.0;
            let v = 110.0 + wave + (noise >> 28) as f32;
            Rgb([
                v as u8,
                (v * 0.6 + fx * 90.0) as u8,
                (v * 0.4 + fy * 120.0) as u8,
            ])
        })
    }

    #[test]
    fn reduced_decoding_looks_like_full_decoding() {
        let gray = |p: &RgbImage| {
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, 90)
                .encode_image(&DynamicImage::ImageRgb8(p.clone()).into_luma8())
                .unwrap();
            out
        };
        for (w, h) in [(1601, 1203), (1203, 1601), (3000, 40), (900, 901)] {
            let picture = photo(w, h);
            for (kind, data) in [
                ("colour", jpeg(&picture)),
                ("grey", gray(&picture)),
                ("turned", with_exif(&jpeg(&picture), 6, None, true)),
                ("mirrored", with_exif(&jpeg(&picture), 2, None, false)),
            ] {
                for px in [48, 96, 256, 600] {
                    let name = format!("{kind} {w}x{h} at {px}");
                    let full = decode(Cursor::new(&data[..]), px, &always()).unwrap();
                    let reduced = match reduced_jpeg(&data, px, &always()) {
                        Reduced::Picture(image) => image,
                        _ if scale_for(w.max(h) as usize, px as usize).is_none() => continue,
                        _ => panic!("{name}: not reduced"),
                    };
                    assert_eq!(
                        (reduced.width, reduced.height),
                        (full.width, full.height),
                        "{name}"
                    );
                    let difference: u64 = reduced
                        .rgba
                        .iter()
                        .zip(&full.rgba)
                        .map(|(a, b)| u64::from(a.abs_diff(*b)))
                        .sum();
                    let mean = difference as f64 / full.rgba.len() as f64;
                    assert!(mean < 3.0, "{name}: {mean}");
                }
            }
        }
        assert!(matches!(
            reduced_jpeg(&jpeg(&photo(900, 900)), 96, &|| true),
            Reduced::Stopped
        ));
        let small = jpeg(&photo(100, 100));
        assert!(matches!(
            reduced_jpeg(&small, 96, &always()),
            Reduced::NotPossible
        ));
    }

    #[test]
    #[ignore = "measurement"]
    fn speed() {
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, w, h, quality) in [
            ("12 MP", 4000, 3000, 92),
            ("24 MP", 6000, 4000, 92),
            ("24 MP fine", 6000, 4000, 98),
        ] {
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, quality)
                .encode_image(&photo(w, h))
                .unwrap();
            files.push((format!("{name}, {} KB", out.len() / 1024), out));
        }
        for (name, data) in &files {
            for px in [96, 256, 512] {
                let mut times = [Vec::new(), Vec::new()];
                for round in 0..18 {
                    let start = std::time::Instant::now();
                    let image = if round % 2 == 0 {
                        decode(Cursor::new(&data[..]), px, &always())
                    } else {
                        from_memory(data, px, &always())
                    };
                    assert!(image.is_some());
                    times[round % 2].push(start.elapsed().as_secs_f64() * 1000.0);
                }
                let [old, new] = times.map(|mut t| {
                    t.sort_by(f64::total_cmp);
                    t[t.len() / 2]
                });
                println!(
                    "{name} at {px}: before {old:.0} ms, now {new:.0} ms ({:+.0} %)",
                    (new / old - 1.0) * 100.0
                );
            }
        }
    }
}
