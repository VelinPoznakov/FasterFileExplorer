//! The icon in the Dock.
use super::icon::area;
pub use crate::types::Progress;
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage, NSImageView, NSRequestUserAttentionType};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage,
    CGImageAlphaInfo, kCGColorSpaceSRGB,
};

/// Pixels of a side: the largest icons in the Dock have 128 points.
const SIDE: u32 = 256;

pub struct Button(());

impl Button {
    pub fn new(_: isize) -> Self {
        Self(())
    }

    /// UI-THREAD.
    pub fn show(&self, progress: Progress) {
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(main);
        let tile = app.dockTile();
        let picture = match progress {
            Progress::None => None,
            _ => icon(&app).and_then(|i| with_bar(&i, progress)),
        };
        let content = picture.map(|p| {
            let size = CGSize::new(f64::from(SIDE) / 2.0, f64::from(SIDE) / 2.0);
            let image = NSImage::initWithCGImage_size(NSImage::alloc(), &p, size);
            NSImageView::imageViewWithImage(&image, main)
        });
        tile.setContentView(content.as_deref().map(|v| &***v));
        tile.display();
    }
}

fn icon(app: &NSApplication) -> Option<Retained<CGImage>> {
    let icon = app.applicationIconImage()?;
    let mut rect = area(SIDE, SIDE);
    // SAFETY: the rectangle is alive during the call; the rest may be left out.
    unsafe { icon.CGImageForProposedRect_context_hints(&mut rect, None, None) }
}

/// The icon with a bar in its lower part.
fn with_bar(icon: &CGImage, progress: Progress) -> Option<CFRetained<CGImage>> {
    const BLUE: [f64; 3] = [0.04, 0.52, 1.0];
    const ORANGE: [f64; 3] = [1.0, 0.62, 0.04];
    let (part, [r, g, b]) = match progress {
        Progress::None => (0.0, BLUE),
        Progress::Unknown => (1.0, BLUE),
        Progress::Percent(p) => (f64::from(p.min(100)) / 100.0, BLUE),
        Progress::Waiting(p) => (f64::from(p.min(100)) / 100.0, ORANGE),
    };
    let side = SIDE as usize;
    // SAFETY: a constant of the system.
    let colors = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    let layout = CGImageAlphaInfo::PremultipliedLast.0;
    // SAFETY: the system provides the memory.
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            side,
            side,
            8,
            0,
            Some(&colors),
            layout,
        )
    }?;
    let context = Some(&*context);
    CGContext::draw_image(context, area(SIDE, SIDE), Some(icon));
    let bar = |inset: f64, part: f64| {
        let (x, y) = (24.0 + inset, 32.0 + inset);
        let width = (f64::from(SIDE) - 2.0 * x) * part;
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, 32.0 - 2.0 * inset))
    };
    CGContext::set_rgb_fill_color(context, 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(context, bar(0.0, 1.0));
    CGContext::set_rgb_fill_color(context, 0.3, 0.3, 0.3, 1.0);
    CGContext::fill_rect(context, bar(4.0, 1.0));
    CGContext::set_rgb_fill_color(context, r, g, b, 1.0);
    CGContext::fill_rect(context, bar(4.0, part));
    CGBitmapContextCreateImage(context)
}

/// Lets the icon jump until the user looks. Does nothing while the program is in front.
pub fn call_user(_: isize) {
    if let Some(main) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(main);
        app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::icon::draw;

    #[test]
    fn the_bar_grows() {
        // Any picture will do.
        let plain = with_bar(&empty(), Progress::Percent(0)).unwrap();
        let blue = |progress| {
            let image = with_bar(&plain, progress).unwrap();
            let image = draw(&image, SIDE, SIDE).unwrap();
            let pixels = image.rgba.as_chunks::<4>().0;
            pixels.iter().filter(|p| p[2] > 200 && p[0] < 50).count()
        };
        let [none, half, all] = [0, 50, 100].map(|p| blue(Progress::Percent(p)));
        assert!(
            none == 0 && half > 1000 && half * 2 - 100 < all,
            "{half} {all}"
        );
        assert_eq!(blue(Progress::Unknown), all);
        assert_eq!(blue(Progress::Waiting(50)), 0, "another colour");
    }

    fn empty() -> CFRetained<CGImage> {
        let colors = CGColorSpace::new_device_rgb().unwrap();
        let layout = CGImageAlphaInfo::PremultipliedLast.0;
        // SAFETY: the system provides the memory.
        let context = unsafe {
            CGBitmapContextCreate(std::ptr::null_mut(), 8, 8, 8, 0, Some(&colors), layout)
        };
        CGBitmapContextCreateImage(context.as_deref()).unwrap()
    }
}
