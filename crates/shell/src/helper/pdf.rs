//! First page of a PDF document, drawn by the component that Windows itself brings along.
use super::stream::FileStream;
use crate::images::Image;
use image::metadata::Orientation;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{IRandomAccessStream, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::Win32::System::WinRT::{
    BSOS_DEFAULT, CreateRandomAccessStreamOverStream, CreateStreamOverRandomAccessStream,
};
use windows::core::GUID;

/// Not in the metadata as a constant. The quickest format to write and to read.
const BMP_ENCODER: GUID = GUID::from_u128(0x69be8bb4_d66d_47c8_865a_ed1589433782);

/// Of the area of a page: 500 % in both directions.
const MAX_SCALE: u64 = 25;

/// Needs a multithreaded apartment. `None` also for documents that need a password.
pub fn page(file: FileStream, px: u32) -> Option<Image> {
    let stream: IStream = file.into();
    // SAFETY: plain call with a valid stream.
    let stream: IRandomAccessStream =
        unsafe { CreateRandomAccessStreamOverStream(&stream, BSOS_DEFAULT) }.ok()?;
    let document = PdfDocument::LoadFromStreamAsync(&stream)
        .ok()?
        .join()
        .ok()?;
    if document.PageCount().ok()? == 0 {
        return None;
    }
    let page = document.GetPage(0).ok()?;
    let size = page.Size().ok()?;
    let (width, height) = fit(size.Width, size.Height, px)?;
    let options = PdfPageRenderOptions::new().ok()?;
    options.SetDestinationWidth(width).ok()?;
    options.SetDestinationHeight(height).ok()?;
    options.SetBitmapEncoderId(BMP_ENCODER).ok()?;
    let output = InMemoryRandomAccessStream::new().ok()?;
    page.RenderWithOptionsToStreamAsync(&output, &options)
        .ok()?
        .join()
        .ok()?;

    // SAFETY: plain call with a valid stream.
    let output: IStream = unsafe { CreateStreamOverRandomAccessStream(&output) }.ok()?;
    // The size is meant in units of 1/96 inch, so the picture is larger if the display is scaled.
    let bitmap = read_all(
        &output,
        u64::from(px) * u64::from(px) * 4 * MAX_SCALE + 4096,
    )?;
    let picture = image::load_from_memory_with_format(&bitmap, image::ImageFormat::Bmp).ok()?;
    // Paper is white, whatever the page leaves out.
    let mut picture = picture.into_rgba8();
    for p in picture.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 255 * (255 - a) + 127) / 255) as u8;
        }
        p[3] = 255;
    }
    let shape = (width, height);
    Some(crate::thumbnail::finish(
        picture.into(),
        shape,
        Orientation::NoTransforms,
        px,
    ))
}

fn fit(width: f32, height: f32, px: u32) -> Option<(u32, u32)> {
    let longer = width.max(height);
    // Also refuses NaN.
    if !(width > 0.0 && height > 0.0 && longer.is_finite()) {
        return None;
    }
    let side = |v: f32| ((v / longer * px as f32).round() as u32).clamp(1, px);
    Some((side(width), side(height)))
}

fn read_all(stream: &IStream, limit: u64) -> Option<Vec<u8>> {
    let mut size = 0;
    // SAFETY: plain calls; the buffer is as large as said, and the number of bytes read is respected.
    unsafe {
        stream.Seek(0, STREAM_SEEK_END, Some(&mut size)).ok()?;
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        if size > limit {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        let mut done = 0;
        while done < data.len() {
            let mut read = 0;
            let rest = &mut data[done..];
            stream
                .Read(rest.as_mut_ptr().cast(), rest.len() as u32, Some(&mut read))
                .ok()
                .ok()?;
            if read == 0 {
                return None;
            }
            done += read as usize;
        }
        Some(data)
    }
}
