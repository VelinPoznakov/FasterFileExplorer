//! The symbols of macOS have no fixed code points, so they are drawn as pictures.
use super::Icon;
use eframe::egui::emath::GuiRounding;
use eframe::egui::{
    Color32, ColorImage, Context, Id, Painter, Pos2, Rect, TextureHandle, TextureOptions, pos2,
    vec2,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

/// By size in pixels; `None` for those that this version of macOS does not have.
type Cache = Arc<Mutex<HashMap<(Icon, u32), Option<TextureHandle>>>>;

/// They are larger than letters of the same size.
const SCALE: f32 = 0.85;

/// Returns false if there is no such symbol.
pub fn paint(painter: &Painter, center: Pos2, icon: Icon, size: f32, color: Color32) -> bool {
    let ppp = painter.ctx().pixels_per_point();
    let px = (size * SCALE * ppp).round().max(1.0) as u32;
    let Some(texture) = texture(painter.ctx(), icon, px) else {
        return false;
    };
    let size = texture.resolution_vec2() / ppp;
    // One pixel of the picture on each of the screen.
    let min = (center - size / 2.0).round_to_pixels(ppp);
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let rect = Rect::from_min_size(min, vec2(size.x, size.y));
    painter.image(texture.id(), rect, whole, color);
    true
}

fn texture(ctx: &Context, icon: Icon, px: u32) -> Option<TextureHandle> {
    let cache: Cache = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Cache>(Id::unique("symbols"))
            .clone()
    });
    if let Some(known) = cache.lock().get(&(icon, px)) {
        return known.clone();
    }
    let made = fx_shell::images::symbol(icon.symbol(), px).map(|image| {
        let size = [image.width as usize, image.height as usize];
        let image = ColorImage::from_rgba_premultiplied(size, &image.rgba);
        ctx.load_texture(icon.symbol(), image, TextureOptions::LINEAR)
    });
    cache.lock().insert((icon, px), made.clone());
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_has_a_symbol() {
        for icon in Icon::ALL {
            let image = fx_shell::images::symbol(icon.symbol(), 28);
            assert!(image.is_some(), "{icon:?}: {}", icon.symbol());
        }
    }
}
