//! Helpers shared by the tests.
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// Create a folder junction, which unlike a symlink needs no special privilege.
pub(crate) fn junction(link: &Path, target: &Path) {
    let line = format!(
        "/c mklink /J \"{}\" \"{}\"",
        link.display(),
        target.display()
    );
    let out = Command::new("cmd").raw_arg(line).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
