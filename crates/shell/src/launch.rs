use crate::host::Host;
use crate::util::{
    Apartment, Pidl, data_object, hwnd, message, shell_item, shell_path, spawn_sta, verbatim, wide,
    windows_dir,
};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;
use windows::Win32::Foundation::{ERROR_NO_ASSOCIATION, HWND};
use windows::Win32::NetworkManagement::WNet::{RESOURCETYPE_DISK, WNetConnectionDialog};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
    SHELLEXECUTEINFOW, SHMultiFileProperties, SHOP_FILEPATH, SHObjectProperties, SHOpenWithDialog,
    SLR_NO_UI, SLR_NOSEARCH, SLR_NOUPDATE, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, Interface, PCWSTR};

pub use crate::types::Program;

const ONLY_MAC: &str = "This is only there on macOS.";
const NO_THREAD: &str = "Windows could not start another thread.";

/// For calls whose windows need a thread that keeps pumping messages after the call returned.
static HOST: LazyLock<Option<Host>> = LazyLock::new(|| Host::start("fx-launch", |_, _, _, _| None));

/// Runs a shell call that may block (slow drives, virus scanners, security prompts) on its own thread.
fn detached(name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    if spawn_sta(name, f) {
        Ok(())
    } else {
        Err(NO_THREAD.to_owned())
    }
}

struct Launch {
    verb: &'static str,
    file: PathBuf,
    params: String,
    dir: PathBuf,
}

impl Launch {
    /// Errors are shown by the system itself, exactly like in Explorer (SEE_MASK_FLAG_NO_UI is not set).
    fn execute(&self) -> windows::core::Result<()> {
        let (verb, file) = (wide(self.verb), wide(&self.file));
        let (params, dir) = (wide(&self.params), wide(&self.dir));
        let or_null = |s: &[u16]| {
            if s.len() > 1 {
                PCWSTR(s.as_ptr())
            } else {
                PCWSTR::null()
            }
        };
        // Overlong paths are only understood as item lists, and cannot be the working directory of a program at all.
        let item = if file.len() > 260 {
            Some(Pidl::of(&shell_item(&self.file)?)?)
        } else {
            None
        };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // The thread ends right after the call, so everything has to be finished by then.
            fMask: SEE_MASK_NOASYNC | if item.is_some() { SEE_MASK_IDLIST } else { 0 },
            lpIDList: item
                .as_ref()
                .map_or(std::ptr::null_mut(), |i| i.as_ptr().cast_mut().cast()),
            lpVerb: or_null(&verb),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: or_null(&params),
            lpDirectory: if dir.len() > 248 {
                PCWSTR::null()
            } else {
                or_null(&dir)
            },
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: the structure and all strings live until the call returns.
        unsafe { ShellExecuteExW(&mut info) }
    }
}

fn folder_of(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).to_owned()
}

/// Path as the shell takes it, refused if the shell would open something else under that name.
fn checked(path: &Path) -> Result<PathBuf, String> {
    shell_path(path)
        .map(|p| p.to_os_string().into())
        .map_err(|e| message(&e))
}

fn has_code(e: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

/// Open with the default program, working directory = containing folder. Does not block on the program.
/// Failures of the program itself are reported by the system's own dialog, as in Explorer.
pub fn open(path: &Path) -> Result<(), String> {
    let file = checked(path)?;
    let launch = Launch {
        verb: "",
        dir: folder_of(&file),
        file,
        params: String::new(),
    };
    detached("fx-open", move || {
        if let Err(e) = launch.execute()
            && has_code(&e, ERROR_NO_ASSOCIATION)
        {
            open_with_dialog(&launch.file);
        }
    })
}

fn open_with_dialog(path: &Path) {
    let file = wide(path);
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    // SAFETY: the structure and string live until the call returns. The only failure is the user closing the dialog.
    let _ = unsafe { SHOpenWithDialog(None, &info) };
}

/// The system "Open with" dialog.
pub fn open_with(path: &Path) -> Result<(), String> {
    let path = checked(path)?;
    detached("fx-open-with", move || open_with_dialog(&path))
}

pub fn run_as_admin(path: &Path) -> Result<(), String> {
    let file = checked(path)?;
    let launch = Launch {
        verb: "runas",
        dir: folder_of(&file),
        file,
        params: String::new(),
    };
    detached("fx-run-as", move || {
        let _ = launch.execute();
    })
}

/// Windows Terminal if installed, else PowerShell, in `dir`.
pub fn open_terminal(dir: &Path) -> Result<(), String> {
    let launch = terminal(
        &checked(dir)?,
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
    );
    detached("fx-terminal", move || {
        let _ = launch.execute();
    })
}

/// Full program paths only: a bare name would be looked up in `dir` first. The folder is passed as working directory,
/// never on a command line, so no name can be misread as an option or another command.
fn terminal(dir: &Path, local_app_data: Option<PathBuf>) -> Launch {
    let wt = local_app_data
        .map(|d| d.join(r"Microsoft\WindowsApps\wt.exe"))
        // An app execution alias is a reparse point that ordinary metadata calls cannot follow.
        .filter(|p| p.is_absolute() && std::fs::symlink_metadata(p).is_ok());
    let (file, params) = match wt {
        Some(wt) => (wt, "-d ."),
        None => (
            windows_dir().join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            "-NoLogo",
        ),
    };
    Launch {
        verb: "",
        file,
        params: params.to_owned(),
        dir: dir.to_owned(),
    }
}

/// Native Properties window for one or several items.
pub fn properties(paths: &[PathBuf]) -> Result<(), String> {
    let paths = paths
        .iter()
        .map(|p| checked(p))
        .collect::<Result<Vec<_>, _>>()?;
    let host = HOST.as_ref().ok_or(NO_THREAD)?;
    let queued = host.run(move || {
        // SAFETY: valid strings / data object; the shell runs the property sheet on a thread of its own.
        unsafe {
            if let [path] = paths.as_slice() {
                let _ = SHObjectProperties(
                    None,
                    SHOP_FILEPATH,
                    &HSTRING::from(path.as_path()),
                    PCWSTR::null(),
                );
            } else if let Ok(data) = data_object(&paths) {
                let _ = SHMultiFileProperties(&data, 0);
            }
        }
    });
    if queued {
        Ok(())
    } else {
        Err(NO_THREAD.to_owned())
    }
}

/// Classic Explorer at this path / `shell:` address (Control Panel, phones and other things we don't host).
pub fn open_in_explorer(target: &str) -> Result<(), String> {
    if target.is_empty() || target.contains('"') {
        return Err(format!("\u{201c}{target}\u{201d} is not a valid location."));
    }
    let target = if target.starts_with(r"\\?\") {
        checked(Path::new(target))?.to_string_lossy().into_owned()
    } else {
        target.to_owned()
    };
    let windows = windows_dir();
    let launch = Launch {
        verb: "",
        file: windows.join("explorer.exe"),
        params: format!("\"{target}\""),
        dir: windows,
    };
    detached("fx-explorer", move || {
        let _ = launch.execute();
    })
}

/// System dialog for mapping a network drive.
pub fn map_network_drive(owner: isize) -> Result<(), String> {
    detached("fx-map-drive", move || {
        // SAFETY: a stale window handle only makes the dialog unowned. Errors are shown by the dialog itself.
        let _ = unsafe { WNetConnectionDialog(hwnd(owner), RESOURCETYPE_DISK.0) };
    })
}

/// Through the shell's own "Eject" command, which flushes and dismounts safely and tells the user when the drive is
/// in use. May take up to two seconds.
pub fn eject(drive_root: &Path) -> Result<(), String> {
    let root = drive_root.to_owned();
    let (tx, rx) = crossbeam_channel::bounded(1);
    let host = HOST.as_ref().ok_or(NO_THREAD)?;
    let started = host.run(move || {
        let result = shell_item(&root)
            .map_err(|e| message(&e))
            .and_then(|item| crate::context_menu::invoke_verb(&item, "eject", HWND::default()));
        let _ = tx.send(result);
    });
    if !started {
        return Err(NO_THREAD.to_owned());
    }
    // Still busy after that: the system reports problems itself.
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or(Ok(()))
}

/// Windows shows a choice of its own: `open_with`.
pub fn programs_for(_: &Path) -> Result<Vec<Program>, String> {
    Err(ONLY_MAC.into())
}

pub fn all_programs() -> Vec<Program> {
    Vec::new()
}

pub fn open_with_program(_: &Path, _: &Path) -> Result<(), String> {
    Err(ONLY_MAC.into())
}

/// Windows asks for the address itself: `map_network_drive`.
pub fn connect(_: &str) -> Result<(), String> {
    Err(ONLY_MAC.into())
}

fn load_shortcut(lnk: &Path) -> Option<IShellLinkW> {
    // SAFETY: plain COM calls with a valid string.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>()
            .ok()?
            .Load(&shell_path(lnk).ok()?, STGM_READ)
            .ok()?;
        Some(link)
    }
}

fn stored_target(link: &IShellLinkW) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    // SAFETY: the buffer is passed with its length; no find data requested.
    unsafe { link.GetPath(&mut buf, std::ptr::null_mut(), 0) }.ok()?;
    Some(PathBuf::from(crate::util::from_buf(&buf))).filter(|p| p.is_absolute())
}

/// Target as stored in the link: no disk or network access besides reading the link. Needs COM on this thread.
pub(crate) fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    stored_target(&load_shortcut(lnk)?)
}

/// Resolve a .lnk to its target without showing UI.
pub fn resolve_shortcut(lnk: &Path) -> Option<PathBuf> {
    let _com = Apartment::enter();
    let link = load_shortcut(lnk)?;
    let target = stored_target(&link)?;
    if target.exists() {
        return Some(target);
    }
    // Moved or renamed: link tracking may still know where it is. The high word limits the time (ms).
    let flags = (SLR_NO_UI.0 | SLR_NOSEARCH.0 | SLR_NOUPDATE.0) as u32 | (500 << 16);
    // SAFETY: plain COM call; no UI, hence no window.
    if unsafe { link.Resolve(HWND::default(), flags) }.is_ok()
        && let Some(found) = stored_target(&link).filter(|p| p.exists())
    {
        return Some(found);
    }
    Some(target)
}

/// The stored target of a .lnk if the target or the icon lies on a server. Only reads the .lnk: nothing is contacted.
pub fn shortcut_on_server(lnk: &Path) -> Option<PathBuf> {
    let _com = Apartment::enter();
    let link = load_shortcut(lnk)?;
    let mut buf = vec![0u16; 1024];
    let mut index = 0;
    // SAFETY: the buffer is passed with its length, `index` is writable.
    let icon = unsafe { link.GetIconLocation(&mut buf, &mut index) }.is_ok() && is_server(&buf);
    let target = stored_target(&link).unwrap_or_default();
    let units: Vec<u16> =
        std::os::windows::ffi::OsStrExt::encode_wide(target.as_os_str()).collect();
    (icon || is_server(&units)).then_some(target)
}

/// `\\server\...` or `\\?\UNC\...`, with either slash; not `\\?\C:\...`.
fn is_server(path: &[u16]) -> bool {
    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    let path = String::from_utf16_lossy(&path[..end])
        .replace('/', "\\")
        .to_ascii_lowercase();
    let Some(rest) = path.strip_prefix(r"\\") else {
        return false;
    };
    rest.starts_with(r"?\unc\") || !(rest.starts_with(r"?\") || rest.starts_with(r".\"))
}

/// Set or clear hidden / read-only.
pub fn set_attributes(path: &Path, set: u32, clear: u32) -> Result<(), String> {
    use fx_core::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
    const EDITABLE: u32 = ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE;
    let old = crate::places::attributes(path)
        .ok_or_else(|| message(&windows::core::Error::from_thread()))?;
    let new = (old & !(clear & EDITABLE)) | (set & EDITABLE);
    if new == old {
        return Ok(());
    }
    let new = if new == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        FILE_FLAGS_AND_ATTRIBUTES(new)
    };
    // SAFETY: valid NUL-terminated path.
    unsafe { SetFileAttributesW(&verbatim(path), new) }.map_err(|e| message(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_paths() {
        let server = |p: &str| is_server(&p.encode_utf16().chain([0, 65]).collect::<Vec<_>>());
        for p in [r"\\nas\x", r"\\?\UNC\nas\x", "//nas/x", r"\\nas@SSL\x"] {
            assert!(server(p), "{p}");
        }
        for p in [
            r"C:\x",
            r"\\?\C:\x",
            r"\x",
            "",
            r"%SystemRoot%\x.dll",
            r"\\.\pipe\x",
        ] {
            assert!(!server(p), "{p}");
        }
    }
    use crate::places::attributes;

    fn make_link(lnk: &Path, target: &Path) {
        let _com = Apartment::enter();
        // SAFETY: plain COM calls with valid strings.
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(&HSTRING::from(target)).unwrap();
            link.cast::<IPersistFile>()
                .unwrap()
                .Save(&HSTRING::from(lnk), true)
                .unwrap();
        }
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn shortcuts() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let dir = PathBuf::from(dir.to_str().unwrap().trim_start_matches(r"\\?\"));
        let (target, lnk) = (dir.join("цел ü.txt"), dir.join("link.lnk"));
        std::fs::write(&target, "x").unwrap();
        make_link(&lnk, &target);
        assert_eq!(resolve_shortcut(&lnk).as_deref(), Some(&*target));
        std::fs::remove_file(&target).unwrap();
        assert!(resolve_shortcut(&lnk).is_some());
        assert_eq!(shortcut_on_server(&lnk), None);
        assert_eq!(resolve_shortcut(&dir.join("missing.lnk")), None);
        std::fs::write(dir.join("broken.lnk"), "not a link").unwrap();
        assert_eq!(resolve_shortcut(&dir.join("broken.lnk")), None);
    }

    #[test]
    fn attribute_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        set_attributes(&file, 0x3, 0).unwrap();
        assert_eq!(attributes(&file).unwrap() & 0x3, 0x3);
        set_attributes(&file, 0x2, 0x1).unwrap();
        assert_eq!(attributes(&file).unwrap() & 0x3, 0x2);
        set_attributes(&file, 0, 0xFFFF_FFFF).unwrap();
        assert_eq!(attributes(&file).unwrap() & 0x3, 0);
        assert!(set_attributes(&dir.path().join("none"), 1, 0).is_err());
    }

    #[test]
    fn terminal_command_is_injection_free() {
        let dir = Path::new(r#"C:\a; calc & "b"#);
        let with_wt = tempfile::tempdir().unwrap();
        let apps = with_wt.path().join(r"Microsoft\WindowsApps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(apps.join("wt.exe"), "").unwrap();
        for launch in [
            terminal(dir, Some(with_wt.path().into())),
            terminal(dir, None),
        ] {
            assert!(launch.file.is_absolute() && launch.file.exists());
            assert!(!launch.params.contains("calc"));
            assert_eq!(launch.dir, dir);
        }
        assert!(open_in_explorer("a\" /select,\"b").is_err());
    }
}
