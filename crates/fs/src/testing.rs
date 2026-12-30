//! Helpers shared by the tests.
use std::path::Path;

/// Create a link to a folder. On Windows a junction, which unlike a symlink needs no special privilege.
#[cfg(windows)]
pub(crate) fn junction(link: &Path, target: &Path) {
    use std::os::windows::process::CommandExt;
    let line = format!(
        "/c mklink /J \"{}\" \"{}\"",
        link.display(),
        target.display()
    );
    let out = std::process::Command::new("cmd")
        .raw_arg(line)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "macos")]
pub(crate) fn junction(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}
