//! Icons that the Finder shows, and how a picture of the system becomes one of ours.
use super::images::extension;
use super::thumbnail::is_cloud_only;
use crate::types::{Image, ImageKey};
use objc2_app_kit::{
    NSFontWeightRegular, NSImage, NSImageNameComputer, NSImageNameFolder, NSImageNameNetwork,
    NSImageNameTrashEmpty, NSImageNameTrashFull, NSImageSymbolConfiguration, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceSRGB,
};
use objc2_foundation::NSString;
use std::path::Path;

/// Not for thumbnails.
pub(super) fn load(key: &ImageKey) -> Option<Image> {
    // SAFETY: constants of the system.
    let (name, px) = unsafe {
        match key {
            ImageKey::Item { path, px } => return of_item(path, *px),
            ImageKey::Ext { ext, px } => return of_type(ext, *px),
            ImageKey::Thumb { .. } => return None,
            ImageKey::Folder { px } => (NSImageNameFolder, *px),
            ImageKey::ThisPc { px } => (NSImageNameComputer, *px),
            ImageKey::Network { px } => (NSImageNameNetwork, *px),
            ImageKey::RecycleBin { px, full: true } => (NSImageNameTrashFull, *px),
            ImageKey::RecycleBin { px, full: false } => (NSImageNameTrashEmpty, *px),
        }
    };
    draw_icon(&*NSImage::imageNamed(name)?, px)
}

fn of_item(path: &Path, px: u32) -> Option<Image> {
    let info = path.symlink_metadata().ok()?;
    // Its own icon would have to be fetched first.
    if is_cloud_only(&info) {
        return of_type(&extension(path), px);
    }
    // Any other name could not be handed over unchanged.
    let path = NSString::from_str(path.to_str()?);
    draw_icon(&NSWorkspace::sharedWorkspace().iconForFile(&path), px)
}

/// The successor of this function needs one more framework for the same result.
#[allow(deprecated)]
fn of_type(ext: &str, px: u32) -> Option<Image> {
    let icon = NSWorkspace::sharedWorkspace().iconForFileType(&NSString::from_str(ext));
    draw_icon(&icon, px)
}

fn draw_icon(icon: &NSImage, px: u32) -> Option<Image> {
    let mut rect = area(px, px);
    // SAFETY: the rectangle is alive during the call; the rest may be left out.
    let image = unsafe { icon.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    draw(&image, px, px)
}

/// One of the symbols that macOS itself uses, in white: colours are multiplied with it. `size` is that of the letters beside
/// it, in pixels.
pub fn symbol(name: &str, size: u32) -> Option<Image> {
    let name = NSString::from_str(name);
    let plain = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None)?;
    // SAFETY: a constant of the system.
    let weight = unsafe { NSFontWeightRegular };
    let look =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(f64::from(size), weight);
    let sized = plain.imageWithSymbolConfiguration(&look)?;
    let (width, height) = (sized.size().width.ceil(), sized.size().height.ceil());
    let mut rect = area(width as u32, height as u32);
    // SAFETY: the rectangle is alive during the call; the rest may be left out.
    let drawn = unsafe { sized.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
    let mut image = draw(&drawn, width as u32, height as u32)?;
    for p in image.rgba.as_chunks_mut::<4>().0 {
        *p = [p[3]; 4];
    }
    Some(image)
}

pub(super) fn area(width: u32, height: u32) -> CGRect {
    let size = CGSize::new(width.into(), height.into());
    CGRect::new(CGPoint::new(0.0, 0.0), size)
}

/// Drawn at this size, in the colours of the screen elements around it.
pub(super) fn draw(image: &CGImage, width: u32, height: u32) -> Option<Image> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let mut rgba = vec![0u8; w * h * 4];
    // SAFETY: a constant of the system.
    let colors = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let layout = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    // SAFETY: the buffer has this size and outlives the context, which is gone at the end of this function.
    let context = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&colors),
            layout,
        )
    }?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    CGContext::draw_image(Some(&context), area(width, height), Some(image));
    drop(context);
    Some(Image {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(key: &ImageKey, px: u32) -> Image {
        let image = load(key).unwrap_or_else(|| panic!("{key:?}"));
        assert_eq!((image.width, image.height), (px, px));
        let pixels = image.rgba.as_chunks::<4>().0;
        assert_eq!(pixels.len(), (px * px) as usize);
        // The Trash can be seen through.
        assert!(pixels.iter().any(|p| p[3] > 100), "{key:?} is empty");
        assert!(pixels.iter().any(|p| p[3] == 0), "{key:?} has no edge");
        let premultiplied = |p: &[u8; 4]| p[..3].iter().all(|c| *c <= p[3]);
        assert!(pixels.iter().all(premultiplied), "{key:?}");
        image
    }

    #[test]
    fn every_kind_has_an_icon() {
        for px in [16, 40, 256] {
            let folder = check(&ImageKey::Folder { px }, px);
            for ext in ["txt", "", "no such type"] {
                let ext = ext.into();
                let file = check(&ImageKey::Ext { ext, px }, px);
                assert_ne!(file.rgba, folder.rgba);
            }
            for key in [
                ImageKey::ThisPc { px },
                ImageKey::Network { px },
                ImageKey::RecycleBin { px, full: true },
                ImageKey::RecycleBin { px, full: false },
            ] {
                check(&key, px);
            }
        }
    }

    #[test]
    fn symbols_are_masks() {
        let image = symbol("folder", 40).unwrap();
        assert!((30..80).contains(&image.width) && (20..60).contains(&image.height));
        let pixels = image.rgba.as_chunks::<4>().0;
        assert!(pixels.contains(&[255; 4]) && pixels.contains(&[0; 4]));
        assert!(symbol("no such symbol", 40).is_none());
    }

    #[test]
    fn items_have_their_own() {
        let item = |path: &str| ImageKey::Item {
            path: path.into(),
            px: 64,
        };
        let finder = check(&item("/System/Library/CoreServices/Finder.app"), 64);
        assert_ne!(finder.rgba, check(&item("/usr"), 64).rgba);
        assert!(load(&item("/no such file.app")).is_none());
    }
}
