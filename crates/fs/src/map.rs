//! Read-only views of large system files (fonts) without copying them into private memory.
#[cfg_attr(windows, path = "map/windows.rs")]
#[cfg_attr(target_os = "macos", path = "map/macos.rs")]
mod system;

pub use system::map_static;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_whole_files_and_survives_failures() {
        // A mapped file cannot be deleted, so use one that exists anyway instead of leaving a temp file behind.
        let exe = std::env::current_exe().unwrap();
        assert!(map_static(&exe) == Some(&std::fs::read(&exe).unwrap()[..]));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty"), b"").unwrap();
        assert_eq!(map_static(&dir.path().join("empty")), None);
        assert_eq!(map_static(&dir.path().join("missing")), None);
        assert_eq!(map_static(dir.path()), None);
    }
}
