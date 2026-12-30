//! One frame of a video, by Media Foundation, without the graphics card. The libraries are loaded at run time: the "N"
//! editions of Windows do not have them, and this program must start there too.
use super::stream::FileStream;
use super::ten_bit::TenBit;
use crate::images::Image;
use image::metadata::Orientation;
use image::{Rgb, RgbImage};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaType, IMFSample, IMFSourceReader,
    MF_BYTESTREAM_CONTENT_TYPE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_VIDEO_ROTATION,
    MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_VERSION, MFMediaType_Video, MFSTARTUP_LITE, MFVideoArea,
    MFVideoFormat_P010, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR, Result, s, w};

type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateAttributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type CreateOver = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
type CreateReader =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;

/// The few functions needed, once started.
pub(super) struct Library {
    create_media_type: Create,
    create_attributes: CreateAttributes,
    create_byte_stream: CreateOver,
    create_reader: CreateReader,
    register_decoder: super::store::RegisterLocal,
}

impl Library {
    /// `None` if this Windows has no Media Foundation.
    pub fn get() -> Option<&'static Self> {
        static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
        LIBRARY.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        // SAFETY: the libraries come from the system folder and stay loaded. The types of the functions are those of
        // mfapi.h and mfreadwrite.h.
        unsafe {
            let platform =
                LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let reader =
                LoadLibraryExW(w!("mfreadwrite.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let get = |name: PCSTR| GetProcAddress(platform, name);
            let startup: Startup = std::mem::transmute(get(s!("MFStartup"))?);
            let create_media_type: Create = std::mem::transmute(get(s!("MFCreateMediaType"))?);
            let create_attributes: CreateAttributes =
                std::mem::transmute(get(s!("MFCreateAttributes"))?);
            let create_byte_stream: CreateOver =
                std::mem::transmute(get(s!("MFCreateMFByteStreamOnStream"))?);
            let create_reader = GetProcAddress(reader, s!("MFCreateSourceReaderFromByteStream"))?;
            let create_reader: CreateReader = std::mem::transmute(create_reader);
            let register_decoder: super::store::RegisterLocal =
                std::mem::transmute(get(s!("MFTRegisterLocal"))?);
            let library = Self {
                create_media_type,
                create_attributes,
                create_byte_stream,
                create_reader,
                register_decoder,
            };
            startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
            Some(library)
        }
    }

    pub fn media_type(&self) -> Result<IMFMediaType> {
        // SAFETY: returns a new object of this type.
        unsafe { created(|out| (self.create_media_type)(out)) }
    }

    pub fn attributes(&self) -> Result<IMFAttributes> {
        // SAFETY: as above.
        unsafe { created(|out| (self.create_attributes)(out, 4)) }
    }

    fn reader(&self, stream: &IStream, content_type: &str) -> Result<IMFSourceReader> {
        // SAFETY: all pointers belong to live objects; both functions return a new object of the type asked for.
        unsafe {
            let bytes: IMFByteStream =
                created(|out| (self.create_byte_stream)(stream.as_raw(), out))?;
            // There is no file name from which the format could be guessed.
            let about: IMFAttributes = bytes.cast()?;
            about.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(content_type))?;
            let attributes = self.attributes()?;
            // Converts whatever the decoder delivers. Without a device for it, nothing uses the graphics card.
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            created(|out| (self.create_reader)(bytes.as_raw(), attributes.as_raw(), out))
        }
    }
}

/// # Safety
/// On success `create` must store an owned reference to a `T`.
unsafe fn created<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut raw = std::ptr::null_mut();
    create(&mut raw).ok()?;
    if raw.is_null() {
        return Err(windows::Win32::Foundation::E_POINTER.into());
    }
    // SAFETY: per contract.
    Ok(unsafe { T::from_raw(raw) })
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const MAX_SIDE: u32 = 8192;
/// Decoders may need several frames before the first one comes out; streams have gaps.
const MAX_READS: usize = 200;
/// Dark frames looked at from one position on, and for how long.
const MAX_DARK: usize = 60;
const MAX_SEARCH: Duration = Duration::from_millis(700);

/// Needs a multithreaded apartment.
pub fn frame(file: FileStream, content_type: &str, px: u32) -> Option<Image> {
    let library = Library::get()?;
    let stream: IStream = file.into();
    // The very beginning is often black or a logo.
    let found = frame_at(library, &stream, content_type, px, &[1, 3, 5, 0]);
    // Now and then Windows believes to be at the end of a camera recording after any search in it, though never without one.
    found.or_else(|| frame_at(library, &stream, content_type, px, &[]))
}

/// The first frame that is not dark, looking from these tenths of the video on; without any, from where the video starts.
/// A dark one is only taken if there is nothing better.
fn frame_at(
    library: &Library,
    stream: &IStream,
    content_type: &str,
    px: u32,
    tenths: &[u64],
) -> Option<Image> {
    let reader = library.reader(stream, content_type).ok()?;
    // SAFETY: plain calls on live objects.
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .ok()?;
        reader.SetStreamSelection(VIDEO, true).ok()?;
        let native = reader.GetNativeMediaType(VIDEO, 0).ok()?;
        let wanted = library.media_type().ok()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
        if reader.SetCurrentMediaType(VIDEO, None, &wanted).is_err() {
            let format = native.GetGUID(&MF_MT_SUBTYPE).ok()?;
            if !super::store::provide(&format, library.register_decoder) {
                return None;
            }
            reader.SetCurrentMediaType(VIDEO, None, &wanted).ok()?;
        }
        let turned = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0);
        let duration = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|v| u64::try_from(&v).ok())
            .unwrap_or(0);

        let mut dark = None;
        let places = tenths
            .iter()
            .map(|t| Some(*t))
            .chain(tenths.is_empty().then_some(None));
        for tenth in places {
            let position = i64::try_from(duration / 10 * tenth.unwrap_or(0)).unwrap_or(0);
            if position == 0 && tenth.is_some_and(|t| t != 0) {
                continue;
            }
            // The first frame needs no search, and some streams cannot be searched at all.
            let first = tenth.is_none() || duration == 0 && dark.is_none();
            if !first
                && reader
                    .SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(position))
                    .is_err()
            {
                continue;
            }
            // Searching ends at a complete frame, which may be far ahead of the position. Usually that one is as good as
            // any other; only if it is dark it is worth going on for a while.
            let start = Instant::now();
            for _ in 0..MAX_DARK {
                let Some(picture) = next_picture(&reader) else {
                    break;
                };
                if !picture.is_dark() {
                    return Some(picture.finish(turned, px));
                }
                dark = Some(picture);
                if start.elapsed() > MAX_SEARCH {
                    break;
                }
            }
        }
        dark.map(|picture| picture.finish(turned, px))
    }
}

struct Picture {
    pixels: RgbImage,
    /// Width and height of one pixel in relation to each other.
    aspect: (u32, u32),
}

impl Picture {
    fn is_dark(&self) -> bool {
        let raw = self.pixels.as_raw();
        let (mut sum, mut count) = (0u64, 0u64);
        for value in raw.iter().step_by((raw.len() / 5000).max(1) | 1) {
            sum += u64::from(*value);
            count += 1;
        }
        sum < count * 18
    }

    /// `turned`: by how much a player turns the frame, in degrees.
    fn finish(self, turned: u32, px: u32) -> Image {
        let (width, height) = self.pixels.dimensions();
        let (x, y) = self.aspect;
        let stretch = |side: u32, by: u32, of: u32| {
            (u64::from(side) * u64::from(by) / u64::from(of)).clamp(1, 65_535) as u32
        };
        let shape = if x > y {
            (stretch(width, x, y), height)
        } else {
            (width, stretch(height, y, x))
        };
        let orientation = match turned {
            90 => Orientation::Rotate90,
            180 => Orientation::Rotate180,
            270 => Orientation::Rotate270,
            _ => Orientation::NoTransforms,
        };
        crate::thumbnail::finish(self.pixels.into(), shape, orientation, px)
    }
}

unsafe fn next_picture(reader: &IMFSourceReader) -> Option<Picture> {
    // SAFETY: plain calls; the out pointers belong to live locals.
    unsafe {
        let mut layout = Layout::of(&reader.GetCurrentMediaType(VIDEO).ok()?)?;
        for _ in 0..MAX_READS {
            let mut flags = 0;
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))
                .ok()?;
            let has = |flag: windows::Win32::Media::MediaFoundation::MF_SOURCE_READER_FLAG| {
                flags & flag.0 as u32 != 0
            };
            if has(MF_SOURCE_READERF_ERROR) {
                return None;
            }
            if has(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED) {
                layout = Layout::of(&reader.GetCurrentMediaType(VIDEO).ok()?)?;
            }
            if let Some(sample) = sample {
                return layout.read(&sample);
            }
            if has(MF_SOURCE_READERF_ENDOFSTREAM) {
                return None;
            }
        }
        None
    }
}

/// How the pixels of a frame lie in memory.
struct Layout {
    stride: i32,
    height: u32,
    /// The part to be shown: left, top, width, height.
    visible: [u32; 4],
    aspect: (u32, u32),
    /// Ten bits per colour, as the converter does not know what to do with them; otherwise RGB32.
    ten_bit: Option<TenBit>,
}

fn pair(kind: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    // SAFETY: plain call.
    let both = unsafe { kind.GetUINT64(key) }.ok()?;
    Some(((both >> 32) as u32, both as u32))
}

impl Layout {
    fn of(kind: &IMFMediaType) -> Option<Self> {
        let (width, height) = pair(kind, &MF_MT_FRAME_SIZE)?;
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return None;
        }
        let sensible = |(x, y): &(u32, u32)| *x > 0 && *y > 0 && x / y < 10 && y / x < 10;
        let aspect = pair(kind, &MF_MT_PIXEL_ASPECT_RATIO)
            .filter(sensible)
            .unwrap_or((1, 1));
        // SAFETY: plain calls.
        let (format, stride) = unsafe {
            (
                kind.GetGUID(&MF_MT_SUBTYPE).ok()?,
                kind.GetUINT32(&MF_MT_DEFAULT_STRIDE),
            )
        };
        let (pixel, ten_bit) = if format == MFVideoFormat_RGB32 {
            (4, None)
        } else if format == MFVideoFormat_P010 {
            (2, Some(TenBit::of(kind)))
        } else {
            return None;
        };
        let stride = stride.map_or((width * pixel) as i32, |s| s as i32);
        if stride.unsigned_abs() < width * pixel || stride.unsigned_abs() > MAX_SIDE * 8 {
            return None;
        }
        Some(Self {
            stride,
            height,
            visible: aperture(kind, width, height).unwrap_or([0, 0, width, height]),
            aspect,
            ten_bit,
        })
    }

    fn read(&self, sample: &IMFSample) -> Option<Picture> {
        // SAFETY: between `Lock` and `Unlock` the buffer holds `len` bytes, which nobody changes.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len)).ok()?;
            let picture = if data.is_null() {
                None
            } else {
                self.copy(std::slice::from_raw_parts(data, len as usize))
            };
            let _ = buffer.Unlock();
            picture
        }
    }

    fn copy(&self, data: &[u8]) -> Option<Picture> {
        if let Some(ten_bit) = &self.ten_bit {
            let stride = usize::try_from(self.stride).ok()?;
            let pixels = ten_bit.convert(data, stride, self.height as usize, self.visible)?;
            return Some(Picture {
                pixels,
                aspect: self.aspect,
            });
        }
        let [left, top, width, height] = self.visible;
        let line = self.stride.unsigned_abs() as usize;
        let mut pixels = RgbImage::new(width, height);
        for (y, out) in pixels.rows_mut().enumerate() {
            let y = y + top as usize;
            // A negative distance means that the picture is upside down in memory.
            let y = if self.stride < 0 {
                self.height as usize - 1 - y
            } else {
                y
            };
            let row = data
                .get(y * line..)?
                .get(left as usize * 4..(left + width) as usize * 4)?;
            for (out, p) in out.zip(row.as_chunks::<4>().0) {
                *out = Rgb([p[2], p[1], p[0]]);
            }
        }
        Some(Picture {
            pixels,
            aspect: self.aspect,
        })
    }
}

/// Coded frames are often a little larger than what is meant to be seen.
fn aperture(kind: &IMFMediaType, width: u32, height: u32) -> Option<[u32; 4]> {
    let mut area = MFVideoArea::default();
    let mut len = 0;
    // SAFETY: the structure consists of integers only and is passed as bytes with its size.
    unsafe {
        let bytes =
            std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>());
        kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, Some(&mut len))
            .ok()?;
    }
    if len as usize != size_of::<MFVideoArea>() {
        return None;
    }
    let part = [
        u32::try_from(area.OffsetX.value).ok()?,
        u32::try_from(area.OffsetY.value).ok()?,
        u32::try_from(area.Area.cx).ok()?,
        u32::try_from(area.Area.cy).ok()?,
    ];
    let inside =
        part[2] > 0 && part[3] > 0 && part[0] + part[2] <= width && part[1] + part[3] <= height;
    inside.then_some(part)
}
