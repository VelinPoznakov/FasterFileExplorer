//! Hiding and locking. Of Windows' attributes, only these two have a counterpart.
use super::disk::{self, Dir, Result, Trouble};
use fx_core::entry::{ATTR_HIDDEN, ATTR_READONLY};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Of the item itself, not of what a link leads to.
pub fn set_attributes(path: &Path, set: u32, clear: u32) -> std::result::Result<(), String> {
    change(path, set, clear).map_err(|e| e.text())
}

fn change(path: &Path, set: u32, clear: u32) -> Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err("This cannot be done with a whole drive.".into());
    };
    if clear & ATTR_HIDDEN != 0 && name.as_bytes().starts_with(b".") {
        return Err(
            "Names that begin with a dot are always hidden. Rename the item to show it.".into(),
        );
    }
    let flags = |mask: u32| {
        let flag = |attribute, flag| if mask & attribute != 0 { flag } else { 0 };
        flag(ATTR_HIDDEN, libc::UF_HIDDEN) | flag(ATTR_READONLY, libc::UF_IMMUTABLE)
    };
    let item = Dir::open(parent)?.item(name)?;
    let facts = disk::facts(&item)?;
    let wanted = (facts.flags | flags(set)) & !flags(clear);
    if wanted == facts.flags {
        return Ok(());
    }
    disk::set_flags(&item, wanted).map_err(|e| match e {
        e if e.is_unsupported() => Trouble::Os(libc::ENOTSUP),
        e => facts.explain(e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hiding_and_locking() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let flags = || {
            let dir = Dir::open(dir.path()).unwrap();
            let flags = dir.stat("a.txt".as_ref()).unwrap().flags;
            flags & (libc::UF_HIDDEN | libc::UF_IMMUTABLE)
        };
        set_attributes(&file, ATTR_HIDDEN | ATTR_READONLY, 0).unwrap();
        assert_eq!(flags(), libc::UF_HIDDEN | libc::UF_IMMUTABLE);
        assert!(std::fs::write(&file, "y").is_err());
        set_attributes(&file, ATTR_HIDDEN, ATTR_READONLY).unwrap();
        assert_eq!(flags(), libc::UF_HIDDEN);
        set_attributes(&file, 0, u32::MAX).unwrap();
        assert_eq!(flags(), 0);
        std::fs::write(&file, "y").unwrap();
        // A link has flags of its own.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        set_attributes(&link, ATTR_HIDDEN, 0).unwrap();
        assert_eq!(flags(), 0);

        let dot = dir.path().join(".dot");
        std::fs::write(&dot, "x").unwrap();
        assert!(set_attributes(&dot, 0, ATTR_HIDDEN).is_err());
        assert!(set_attributes(&dir.path().join("none"), ATTR_HIDDEN, 0).is_err());
        assert!(set_attributes(Path::new("/"), ATTR_HIDDEN, 0).is_err());
    }
}
