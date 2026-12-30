//! Decoders that come from the Store (HEVC, VP9, AV1, MPEG-2). Windows does not find them inside of a container, although
//! they may be used there. So they are looked for here and made known to this process alone.
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_POINTER, ERROR_SUCCESS};
use windows::Win32::Media::MediaFoundation::{
    MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO,
};
use windows::Win32::Storage::Packaging::Appx::{
    GetPackagePathByFullName, GetPackagesByPackageFamily,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::Win32::System::WinRT::IActivationFactory;
use windows::core::{
    BOOL, Error, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result,
    implement, s,
};

/// All by Microsoft: the end of the name is derived from the publisher, whose signature Windows has checked.
const FAMILIES: [&str; 5] = [
    "Microsoft.HEVCVideoExtension_8wekyb3d8bbwe",
    "Microsoft.HEVCVideoExtensions_8wekyb3d8bbwe",
    "Microsoft.VP9VideoExtensions_8wekyb3d8bbwe",
    "Microsoft.AV1VideoExtension_8wekyb3d8bbwe",
    "Microsoft.MPEG2VideoExtension_8wekyb3d8bbwe",
];
const ARCHITECTURE: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};
/// Far more than any such file has.
const MAX_MANIFEST: u64 = 1 << 20;

/// `MFTRegisterLocal` of mfapi.h.
pub type RegisterLocal = unsafe extern "system" fn(
    factory: *mut c_void,
    category: *const GUID,
    name: PCWSTR,
    flags: u32,
    input_count: u32,
    inputs: *const MFT_REGISTER_TYPE_INFO,
    output_count: u32,
    outputs: *const MFT_REGISTER_TYPE_INFO,
) -> HRESULT;

/// Makes the installed ones known, once. Is there one for this format?
pub fn provide(format: &GUID, register: RegisterLocal) -> bool {
    static FORMATS: OnceLock<Vec<GUID>> = OnceLock::new();
    FORMATS
        .get_or_init(|| {
            let mut formats = Vec::new();
            for decoder in FAMILIES
                .iter()
                .filter_map(|f| folder(f))
                .flat_map(|f| decoders(&f))
            {
                let inputs = decoder.formats.clone();
                if decoder.register(register).is_ok() {
                    formats.extend(inputs);
                }
            }
            formats
        })
        .contains(format)
}

#[cfg(test)]
pub fn is_installed(format: &str) -> bool {
    let fits = |family: &&&str| family.contains(format);
    FAMILIES.iter().filter(fits).any(|f| folder(f).is_some())
}

/// Where the package is installed, if it is.
fn folder(family: &str) -> Option<PathBuf> {
    let family = HSTRING::from(family);
    let (mut count, mut len) = (0, 0);
    // SAFETY: the first call only tells the sizes, the second gets room of these sizes. The names point into the buffer,
    // which outlives them. The same goes for the path.
    unsafe {
        let _ = GetPackagesByPackageFamily(&family, &mut count, None, &mut len, None);
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buffer = vec![0u16; len as usize];
        GetPackagesByPackageFamily(
            &family,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut len,
            Some(PWSTR(buffer.as_mut_ptr())),
        )
        .ok()
        .ok()?;
        let name = PCWSTR(names.first()?.0);
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let result = GetPackagePathByFullName(name, &mut len, Some(PWSTR(path.as_mut_ptr())));
        let len = (len as usize).checked_sub(1)?;
        (result == ERROR_SUCCESS).then(|| {
            PathBuf::from(String::from_utf16_lossy(
                path.get(..len).unwrap_or_default(),
            ))
        })
    }
}

struct Decoder {
    library: PathBuf,
    class: String,
    formats: Vec<GUID>,
}

fn decoders(folder: &Path) -> Vec<Decoder> {
    let manifest = folder.join("AppxManifest.xml");
    let small = std::fs::metadata(&manifest).is_ok_and(|m| m.len() <= MAX_MANIFEST);
    let text = small.then(|| std::fs::read_to_string(&manifest).ok());
    text.flatten()
        .map(|t| described(&t, folder))
        .unwrap_or_default()
}

/// What the package says about itself. These files are written by a program, always in the same form, so that no
/// understanding of XML is needed.
fn described(manifest: &str, folder: &Path) -> Vec<Decoder> {
    let value = |tag: &str, name: &str| -> Option<String> {
        let after = tag.split_once(&format!("{name}=\""))?.1;
        Some(after.split_once('"')?.0.to_owned())
    };
    let codecs = manifest.split(":MediaCodec ").skip(1);
    codecs
        .filter_map(|codec| {
            let tag = codec.split_once('>')?.0;
            let fits = value(tag, "Category")? == "videoDecoder"
                && value(tag, "ProcessorArchitecture").is_none_or(|a| a == ARCHITECTURE);
            let library = value(tag, "Path")?;
            // Only from the package itself.
            if !fits || library.contains("..") || library.contains(':') || library.starts_with('\\')
            {
                return None;
            }
            let inputs = codec
                .split_once(":InputTypes>")?
                .1
                .split_once(":InputTypes>")?
                .0;
            Some(Decoder {
                library: folder.join(library),
                class: value(tag, "ActivatableClassId")?,
                formats: inputs
                    .split("<")
                    .filter_map(|t| value(t, "SubType"))
                    .filter_map(|g| GUID::try_from(g.as_str()).ok())
                    .collect(),
            })
        })
        .collect()
}

impl Decoder {
    fn register(self, register: RegisterLocal) -> Result<()> {
        let inputs: Vec<_> = self
            .formats
            .iter()
            .map(|format| MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: *format,
            })
            .collect();
        let name = HSTRING::from(&self.class);
        let factory: IClassFactory = Factory(self).into();
        // SAFETY: everything passed outlives the call; Windows takes a reference of its own to the factory.
        unsafe {
            register(
                factory.as_raw(),
                &MFT_CATEGORY_VIDEO_DECODER,
                PCWSTR(name.as_ptr()),
                MFT_ENUM_FLAG_SYNCMFT.0 as u32,
                inputs.len() as u32,
                inputs.as_ptr(),
                0,
                std::ptr::null(),
            )
        }
        .ok()
    }

    fn create(&self) -> Result<IUnknown> {
        type GetFactory =
            unsafe extern "system" fn(class: *mut c_void, factory: *mut *mut c_void) -> HRESULT;
        // SAFETY: the library belongs to a package of Microsoft, in a folder that only Windows can write to, and stays
        // loaded. The function is the one every such library has, of the type above; it returns a new object.
        unsafe {
            let library = LoadLibraryExW(
                &HSTRING::from(self.library.as_os_str()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )?;
            let get = GetProcAddress(library, s!("DllGetActivationFactory"))
                .ok_or_else(Error::from_thread)?;
            let get: GetFactory = std::mem::transmute(get);
            let class = HSTRING::from(&self.class);
            let mut raw = std::ptr::null_mut();
            get(std::mem::transmute_copy(&class), &mut raw).ok()?;
            if raw.is_null() {
                return Err(E_POINTER.into());
            }
            IActivationFactory::from_raw(raw).ActivateInstance()?.cast()
        }
    }
}

#[implement(IClassFactory)]
struct Factory(Decoder);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        kind: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if kind.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: the caller provides room for a pointer, and the id of an interface.
        unsafe {
            *out = std::ptr::null_mut();
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            self.0.create()?.query(kind, out).ok()
        }
    }
    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_what_packages_say() {
        let codec = |category: &str, architecture: &str, path: &str| {
            format!(
                r#"<uap4:Extension Category="windows.mediaCodec">
  <uap4:MediaCodec DisplayName="X" Category="{category}" wincap3:ActivatableClassId="A.B" wincap3:Path="{path}"
    wincap3:ProcessorArchitecture="{architecture}"><uap4:MediaEncodingProperties><uap4:InputTypes>
      <!-- HEVC --><uap4:InputType SubType="43564548-0000-0010-8000-00AA00389B71" />
      <uap4:InputType SubType="nonsense" />
    </uap4:InputTypes><uap4:OutputTypes>
      <uap4:OutputType SubType="3231564e-0000-0010-8000-00aa00389b71" />
    </uap4:OutputTypes></uap4:MediaEncodingProperties></uap4:MediaCodec></uap4:Extension>"#
            )
        };
        let folder = Path::new(r"C:\packages\x");
        let all = [
            codec("videoEncoder", ARCHITECTURE, r"x64\a.dll"),
            codec("videoDecoder", "x86", r"x86\a.dll"),
            codec("videoDecoder", ARCHITECTURE, r"x64\good.dll"),
            codec("videoDecoder", ARCHITECTURE, r"..\..\a.dll"),
            codec("videoDecoder", ARCHITECTURE, r"D:\a.dll"),
            codec("videoDecoder", ARCHITECTURE, r"\\server\a.dll"),
        ];
        let found = described(&all.concat(), folder);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].library, folder.join(r"x64\good.dll"));
        assert_eq!(found[0].class, "A.B");
        assert_eq!(
            found[0].formats,
            [GUID::from_u128(0x43564548_0000_0010_8000_00AA00389B71)]
        );
        for text in [
            "",
            "<",
            "<a:MediaCodec ",
            "<a:MediaCodec Category=\"videoDecoder",
            "<a:MediaCodec >",
        ] {
            assert!(described(text, folder).is_empty(), "{text}");
        }
    }
}
