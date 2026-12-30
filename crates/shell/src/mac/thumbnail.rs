//! Thumbnails of files. Pictures are decoded with ImageIO in this process, videos and documents by Quick Look, which works
//! in processes of its own.
use super::icon::draw;
use super::images::extension;
use crate::types::Image;
use block2::RcBlock;
use crossbeam_channel::{RecvTimeoutError, bounded};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGSize,
};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSError, NSURL};
use objc2_image_io::{
    CGImageSource, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceShouldCache, kCGImageSourceThumbnailMaxPixelSize,
};
use objc2_quick_look_thumbnailing::{
    QLThumbnailGenerationRequest, QLThumbnailGenerationRequestRepresentationTypes,
    QLThumbnailGenerator, QLThumbnailRepresentation,
};
use parking_lot::Mutex;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::macos::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// Pictures larger than this are not worth the time and memory (a decoded pixel takes four bytes).
const MAX_MEMORY: u64 = 400 << 20;
/// Only one picture that takes more than this is decoded at a time.
const LARGE_MEMORY: u64 = 100 << 20;
const MAX_FILE: u64 = 300 << 20;
const LARGE_FILE: u64 = 48 << 20;
/// For a video or document.
const PATIENCE: Duration = Duration::from_secs(20);

/// Types that may have a thumbnail, by extension (any case).
pub fn is_supported(ext: &str) -> bool {
    is_picture(ext) || is_foreign(ext)
}

fn is_picture(ext: &str) -> bool {
    const TYPES: [&str; 16] = [
        "png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "dib", "webp", "ico", "tif", "tiff",
        "apng", "heic", "heif", "icns",
    ];
    TYPES.iter().any(|t| t.eq_ignore_ascii_case(ext))
}

/// Left to Quick Look.
pub(super) fn is_foreign(ext: &str) -> bool {
    const TYPES: [&str; 25] = [
        "pdf", "mp4", "m4v", "mov", "3gp", "3g2", "avi", "mpg", "mpeg", "docx", "docm", "dotx",
        "xlsx", "xlsm", "xltx", "pptx", "pptm", "ppsx", "potx", "odt", "ods", "odp", "pages",
        "numbers", "key",
    ];
    TYPES.iter().any(|t| t.eq_ignore_ascii_case(ext))
}

/// The content of the file, or the list of names in the folder, is only in the cloud.
pub(super) fn is_cloud_only(info: &Metadata) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    info.st_flags() & SF_DATALESS != 0
}

/// Picture fitted into `px` x `px`, never enlarged. `stopped` is asked between the steps.
pub(super) fn load(path: &Path, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    let ext = extension(path);
    if px == 0 || !is_supported(&ext) {
        return None;
    }
    let (file, size) = open(path)?;
    if is_picture(&ext) {
        decode(file, size, px, stopped)
    } else if is_local(&file) {
        drop(file);
        preview(path, px, stopped)
    } else {
        None
    }
}

/// Files whose content is on this computer, and nothing else: a pipe would let us wait for somebody who writes into it.
fn open(path: &Path) -> Option<(File, u64)> {
    // Asked before opening, which could already start a download.
    if is_cloud_only(&path.metadata().ok()?) {
        return None;
    }
    let mut options = OpenOptions::new();
    let options = options.read(true).custom_flags(libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let info = file.metadata().ok()?;
    (info.is_file() && !is_cloud_only(&info)).then_some((file, info.len()))
}

/// Not on another computer: Quick Look may read all of a video.
fn is_local(file: &File) -> bool {
    // SAFETY: plain data, for which zeros are valid.
    let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the file is open; the structure is written by the call.
    let ok = unsafe { libc::fstatfs(file.as_raw_fd(), &mut volume) } == 0;
    ok && volume.f_flags & libc::MNT_LOCAL as u32 != 0
}

fn decode(file: File, size: u64, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    static LARGE: Mutex<()> = Mutex::new(());
    if size > MAX_FILE {
        return None;
    }
    let mut large = (size > LARGE_FILE).then(|| LARGE.lock());
    if stopped() {
        return None;
    }
    // Read at once: the file is open only for a moment, and one that shrinks meanwhile does no harm.
    let mut data = Vec::with_capacity(size as usize + 1);
    file.take(MAX_FILE).read_to_end(&mut data).ok()?;
    let data = CFData::from_bytes(&data);
    if stopped() {
        return None;
    }
    // SAFETY: valid data and no options.
    let source = unsafe { CGImageSource::with_data(&data, None) }?;
    // SAFETY: no preconditions.
    let count = unsafe { source.count() };
    // Files of icons contain the same one in several sizes.
    let sizes = (0..count.min(32)).filter_map(|i| Some((dimensions(&source, i)?, i)));
    let ((width, height), index) = if is_icon(&source) {
        sizes.max_by_key(|((w, h), _)| w * h)?
    } else {
        let mut sizes = sizes;
        sizes.next()?
    };
    let memory = width.checked_mul(height)?.checked_mul(4)?;
    if memory == 0 || memory > MAX_MEMORY {
        return None;
    }
    if memory > LARGE_MEMORY && large.is_none() {
        large = Some(LARGE.lock());
    }
    if stopped() {
        return None;
    }
    let side = u64::from(px).min(width.max(height));
    let image = reduced(&source, index, side as i64)?;
    drop(large);
    let (width, height) = fit(&image, px);
    draw(&image, width, height)
}

fn is_icon(source: &CGImageSource) -> bool {
    // SAFETY: no preconditions.
    let kind = unsafe { source.r#type() };
    kind.is_some_and(|k| ["com.microsoft.ico", "com.apple.icns"].contains(&&*k.to_string()))
}

/// Width and height in pixels.
fn dimensions(source: &CGImageSource, index: usize) -> Option<(u64, u64)> {
    // SAFETY: the index is checked by the call.
    let all = unsafe { source.properties_at_index(index, None) }?;
    // SAFETY: the keys of these are strings, and any object is a `CFType`.
    let all: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(all) };
    let number = |key: &CFString| {
        let value = all.get(key)?.downcast::<CFNumber>().ok()?;
        u64::try_from(value.as_i64()?).ok()
    };
    // SAFETY: constants of the system.
    unsafe {
        Some((
            number(kCGImagePropertyPixelWidth)?,
            number(kCGImagePropertyPixelHeight)?,
        ))
    }
}

/// Decoded at a reduced size right away where the format allows it, and turned the way the camera was held.
fn reduced(source: &CGImageSource, index: usize, side: i64) -> Option<CFRetained<CGImage>> {
    let side = CFNumber::new_i64(side);
    let (yes, no) = (CFBoolean::new(true), CFBoolean::new(false));
    // SAFETY: the keys are constants of the system, and the values have the types that they ask for.
    unsafe {
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[
                kCGImageSourceCreateThumbnailFromImageAlways,
                kCGImageSourceCreateThumbnailWithTransform,
                kCGImageSourceThumbnailMaxPixelSize,
                kCGImageSourceShouldCache,
            ],
            &[yes.as_ref(), yes.as_ref(), side.as_ref(), no.as_ref()],
        );
        source.thumbnail_at_index(index, Some(options.as_opaque()))
    }
}

/// Size at which it fits into `px` x `px`, never enlarged.
fn fit(image: &CGImage, px: u32) -> (u32, u32) {
    let (w, h) = (
        CGImage::width(Some(image)) as f64,
        CGImage::height(Some(image)) as f64,
    );
    let scale = (f64::from(px) / w.max(h).max(1.0)).min(1.0);
    let side = |s: f64| (s * scale).round().max(1.0) as u32;
    (side(w), side(h))
}

fn preview(path: &Path, px: u32, stopped: &dyn Fn() -> bool) -> Option<Image> {
    let url = NSURL::from_file_path(path)?;
    let size = CGSize::new(px.into(), px.into());
    // No icon in its place: the program draws its own.
    let wanted = QLThumbnailGenerationRequestRepresentationTypes::Thumbnail;
    // SAFETY: a valid address, size and scale.
    let request = unsafe {
        QLThumbnailGenerationRequest::initWithFileAtURL_size_scale_representationTypes(
            QLThumbnailGenerationRequest::alloc(),
            &url,
            size,
            1.0,
            wanted,
        )
    };
    let (tx, rx) = bounded(1);
    let answer = RcBlock::new(
        move |found: *mut QLThumbnailRepresentation, _: *mut NSError| {
            // SAFETY: null or a valid object.
            let image = unsafe { found.as_ref().map(|f| f.CGImage()) };
            let image = image.and_then(|i| {
                let (width, height) = fit(&i, px);
                draw(&i, width, height)
            });
            let _ = tx.try_send(image);
        },
    );
    // SAFETY: the generator copies the block, which can be called from any thread.
    let generator: Retained<QLThumbnailGenerator> = unsafe {
        let generator = QLThumbnailGenerator::sharedGenerator();
        generator.generateBestRepresentationForRequest_completionHandler(&request, &answer);
        generator
    };
    let start = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(image) => return image,
            Err(RecvTimeoutError::Timeout) if !stopped() && start.elapsed() < PATIENCE => {}
            Err(_) => {
                // SAFETY: the request that was handed over above.
                unsafe { generator.cancelRequest(&request) };
                return None;
            }
        }
    }
}

/// A picture file of one colour.
#[cfg(test)]
pub(super) fn bitmap(width: u32, height: u32, [r, g, b]: [u8; 3]) -> Vec<u8> {
    let line = (width * 3).next_multiple_of(4);
    let size = line * height;
    let mut file = b"BM".to_vec();
    for n in [54 + size, 0, 54, 40, width, height, 1 | 24 << 16, 0, size] {
        file.extend(n.to_le_bytes());
    }
    file.extend([0; 16]);
    for _ in 0..height {
        let start = file.len();
        file.extend([b, g, r].repeat(width as usize));
        file.resize(start + line as usize, 0);
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    const GO_ON: &dyn Fn() -> bool = &|| false;

    fn written(name: &str, data: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        (dir, path)
    }

    #[test]
    fn pictures_fit_and_are_never_enlarged() {
        let (_dir, path) = written("жук.BMP", &bitmap(300, 100, [200, 100, 50]));
        for (px, size) in [(30, (30, 10)), (300, (300, 100)), (1000, (300, 100))] {
            let image = load(&path, px, GO_ON).unwrap();
            assert_eq!((image.width, image.height), size);
            for p in image.rgba.as_chunks::<4>().0 {
                let near = p.iter().zip([200, 100, 50, 255]);
                assert!(near.into_iter().all(|(a, b)| a.abs_diff(b) < 4), "{p:?}");
            }
        }
        assert!(load(&path, 0, GO_ON).is_none());
        assert!(load(&path, 30, &|| true).is_none());
    }

    #[test]
    fn what_is_no_picture_has_none() {
        for (name, data) in [
            ("a.png", &b"not a picture"[..]),
            ("a.jpg", b""),
            ("a.txt", b"text"),
            ("a.mp4", b"not a video"),
            ("a.pdf", b"not a document"),
        ] {
            let (_dir, path) = written(name, data);
            assert!(load(&path, 64, GO_ON).is_none(), "{name}");
        }
        assert!(load(Path::new("/no such file.png"), 64, GO_ON).is_none());
        // A folder, and a pipe that nobody writes into.
        let dir = tempfile::tempdir().unwrap();
        let (folder, pipe) = (dir.path().join("a.png"), dir.path().join("b.png"));
        std::fs::create_dir(&folder).unwrap();
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: a valid name.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(load(&folder, 64, GO_ON).is_none() && load(&pipe, 64, GO_ON).is_none());
    }

    /// One page of 200 x 100 points, half of it red.
    #[test]
    fn documents_come_from_quick_look() {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut places = Vec::new();
        let content = "1 0 0 rg 0 0 200 100 re f";
        for (n, object) in [
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<<>>>>"
                .to_owned(),
            format!(
                "<</Length {}>>\nstream\n{content}\nendstream",
                content.len()
            ),
        ]
        .iter()
        .enumerate()
        {
            places.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", n + 1).bytes());
        }
        let table = pdf.len();
        pdf.extend(b"xref\n0 5\n0000000000 65535 f \n");
        for place in places {
            pdf.extend(format!("{place:010} 00000 n \n").bytes());
        }
        pdf.extend(format!("trailer<</Size 5/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n").bytes());
        let (_dir, path) = written("page.pdf", &pdf);
        let image = load(&path, 128, GO_ON).expect("Quick Look has no picture");
        assert!(image.width <= 128 && image.height <= 128);
        let middle = (image.height / 2 * image.width + image.width / 2) as usize;
        let [r, g, b, a] = image.rgba.as_chunks::<4>().0[middle];
        assert!(r > 200 && g < 60 && b < 60 && a == 255, "{r} {g} {b} {a}");
    }
}
