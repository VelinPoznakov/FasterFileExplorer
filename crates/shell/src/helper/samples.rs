//! Small PDF documents and videos for the tests.
use super::video::Library;
use std::ffi::c_void;
use std::path::Path;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFSample, IMFSinkWriter, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MFMediaType_Video, MFVideoFormat_H264, MFVideoFormat_RGB32,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{HRESULT, HSTRING, Interface, PCSTR, PCWSTR, s, w};

/// One page of `width` x `height` points, red on the left and blue on the right.
pub fn pdf(width: u32, height: u32, encrypted: bool) -> Vec<u8> {
    let half = width / 2;
    let content = format!(
        "0.86 0.08 0.08 rg 0 0 {half} {height} re f 0.08 0.08 0.86 rg {half} 0 {half} {height} re f"
    );
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R /Resources << >> >>"
        ),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        // Makes the file large enough to be worth a look.
        format!("({})", "x".repeat(2000)),
    ];
    let mut trailer = String::new();
    if encrypted {
        let key = "41".repeat(32);
        objects.push(format!(
            "<< /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O <{key}> /U <{key}> >>"
        ));
        trailer = format!("/Encrypt 6 0 R /ID [<{0}> <{0}>]", "42".repeat(16));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut places = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        places.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let table = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for place in places {
        out.extend(format!("{place:010} 00000 n \n").bytes());
    }
    let size = objects.len() + 1;
    out.extend(
        format!("trailer\n<< /Size {size} /Root 1 0 R {trailer} >>\nstartxref\n{table}\n%%EOF\n")
            .bytes(),
    );
    out
}

/// H.264 in an .mp4 file: `dark` black frames, then `light` ones that are red on the left and blue on the right; ten per
/// second. `None` if this Windows cannot write such files.
pub fn mp4(
    path: &Path,
    width: u32,
    height: u32,
    aspect: (u32, u32),
    dark: u32,
    light: u32,
) -> Option<()> {
    let library = Library::get()?;
    let pair = |a: u32, b: u32| u64::from(a) << 32 | u64::from(b);
    // SAFETY: the types of the functions are those of mfapi.h and mfreadwrite.h; all pointers belong to live objects.
    unsafe {
        let function =
            |module: PCWSTR, name: PCSTR| GetProcAddress(GetModuleHandleW(module).ok()?, name);
        let new_writer: unsafe extern "system" fn(
            PCWSTR,
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = std::mem::transmute(function(
            w!("mfreadwrite.dll"),
            s!("MFCreateSinkWriterFromURL"),
        )?);
        let new_sample: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT =
            std::mem::transmute(function(w!("mfplat.dll"), s!("MFCreateSample"))?);
        let new_buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(function(w!("mfplat.dll"), s!("MFCreateMemoryBuffer"))?);

        let mut raw = std::ptr::null_mut();
        let null = std::ptr::null_mut();
        new_writer(
            PCWSTR(HSTRING::from(path.as_os_str()).as_ptr()),
            null,
            null,
            &mut raw,
        )
        .ok()
        .ok()?;
        let writer = IMFSinkWriter::from_raw(raw);
        let kind = |format| {
            let kind = library.media_type()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, format)?;
            kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
            kind.SetUINT64(&MF_MT_FRAME_RATE, pair(10, 1))?;
            kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(aspect.0, aspect.1))?;
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
            windows::core::Result::Ok(kind)
        };
        let output = kind(&MFVideoFormat_H264).ok()?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, 1_000_000).ok()?;
        let stream = writer.AddStream(&output).ok()?;
        writer
            .SetInputMediaType(stream, &kind(&MFVideoFormat_RGB32).ok()?, None)
            .ok()?;
        writer.BeginWriting().ok()?;
        let len = width * height * 4;
        for i in 0..dark + light {
            new_buffer(len, &mut raw).ok().ok()?;
            let buffer = IMFMediaBuffer::from_raw(raw);
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).ok()?;
            let pixels = std::slice::from_raw_parts_mut(data, len as usize);
            for (at, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let left = at as u32 % width < width / 2;
                *p = match (i < dark, left) {
                    (true, _) => [0, 0, 0, 0],
                    (_, true) => [20, 20, 220, 0],
                    (_, false) => [220, 20, 20, 0],
                };
            }
            buffer.Unlock().ok()?;
            buffer.SetCurrentLength(len).ok()?;
            new_sample(&mut raw).ok().ok()?;
            let sample = IMFSample::from_raw(raw);
            sample.AddBuffer(&buffer).ok()?;
            sample.SetSampleTime(i64::from(i) * 1_000_000).ok()?;
            sample.SetSampleDuration(1_000_000).ok()?;
            writer.WriteSample(stream, &sample).ok()?;
        }
        writer.Finalize().ok()
    }
}

/// Marks a video as recorded with the camera turned: players have to turn it right by 90 degrees.
pub fn turn(mp4: &mut [u8]) {
    let at = mp4.windows(4).position(|w| w == b"tkhd").expect("no track");
    let version = mp4[at + 4];
    let matrix = at + 4 + if version == 1 { 52 } else { 40 };
    let numbers = [0i32, 0x1_0000, 0, -0x1_0000, 0, 0, 0, 0, 0x4000_0000];
    for (i, n) in numbers.iter().enumerate() {
        mp4[matrix + i * 4..matrix + i * 4 + 4].copy_from_slice(&n.to_be_bytes());
    }
}
