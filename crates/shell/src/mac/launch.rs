//! Opening things through `/usr/bin/open`, which does what a double click in the Finder does. No shell is involved, and only
//! absolute paths are passed on, so no name can be misread as an option or a command.
use super::{NO_CHANGES_YET, NOT_YET};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TERMINAL: &str = "com.apple.Terminal";

/// Waits until the system has passed `what` on to a program, not for the program itself.
fn run(options: &[&str], what: &OsStr) -> Result<(), String> {
    let result = Command::new("/usr/bin/open")
        .args(options)
        // Everything behind this is a name.
        .arg("--")
        .arg(what)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if result.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&result.stderr);
    let error = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("?");
    Err(format!("macOS could not open this: {error}"))
}

fn run_with_path(options: &[&str], path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        let name = path.display();
        return Err(format!("\u{201c}{name}\u{201d} is not a valid location."));
    }
    run(options, path.as_os_str())
}

/// Open with the default program.
pub fn open(path: &Path) -> Result<(), String> {
    run_with_path(&[], path)
}

pub fn open_with(_: &Path) -> Result<(), String> {
    Err(NOT_YET.into())
}

pub fn run_as_admin(_: &Path) -> Result<(), String> {
    Err(NOT_YET.into())
}

pub fn open_terminal(dir: &Path) -> Result<(), String> {
    run_with_path(&["-b", TERMINAL], dir)
}

pub fn properties(_: &[PathBuf]) -> Result<(), String> {
    Err(NOT_YET.into())
}

/// Web pages in the browser, items on the disk selected in the Finder.
pub fn open_in_explorer(target: &str) -> Result<(), String> {
    if target.starts_with("https://") || target.starts_with("http://") {
        run(&[], target.as_ref())
    } else if target.starts_with('/') {
        run_with_path(&["-R"], Path::new(target))
    } else {
        Err(NOT_YET.into())
    }
}

pub fn map_network_drive(_: isize) -> Result<(), String> {
    Err(NOT_YET.into())
}

pub fn eject(_: &Path) -> Result<(), String> {
    Err(NOT_YET.into())
}

/// Shortcuts of Windows lead nowhere here.
pub fn resolve_shortcut(_: &Path) -> Option<PathBuf> {
    None
}

pub fn shortcut_on_server(_: &Path) -> Option<PathBuf> {
    None
}

pub fn set_attributes(_: &Path, _: u32, _: u32) -> Result<(), String> {
    Err(NO_CHANGES_YET.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only with things that do not exist: nothing may open.
    #[test]
    fn failures_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        // Would open a new window of the Finder if it were taken for an option.
        for name in ["none.txt", "-R", "$(touch x)"] {
            let missing = dir.path().join(name);
            for result in [open(&missing), open_terminal(&missing)] {
                let error = result.unwrap_err();
                assert!(
                    error.contains(name) && error.contains("not exist"),
                    "{error}"
                );
            }
        }
        // The system accepts "--" as the end of the options.
        let error = run(&[], "-R".as_ref()).unwrap_err();
        assert!(error.contains("not exist"), "{error}");
        assert!(open(Path::new("relative")).is_err());
        for target in ["", "-a", "shell:Home", "\\\\server"] {
            assert_eq!(open_in_explorer(target), Err(NOT_YET.into()));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
