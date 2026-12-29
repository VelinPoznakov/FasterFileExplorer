//! Menus, dialogs and panels slide a few points into their place while egui fades them in.
use eframe::egui::{self, Id, LayerId, Order, emath::TSTransform, vec2};
use std::collections::HashMap;

const TIME: f64 = 0.16;
const WAY: f32 = 6.0;

/// When each floating layer appeared.
#[derive(Clone, Default)]
struct Seen(HashMap<LayerId, f64>);

/// Call after everything has been drawn. Only moves the picture; positions for the pointer are final from the start.
pub fn slide_in(ctx: &egui::Context) {
    let still = ctx.global_style().animation_time == 0.0;
    let now = ctx.input(|i| i.time);
    let id = Id::unique("fx-slide-in");
    let mut seen: Seen = ctx.data_mut(|d| d.remove_temp(id)).unwrap_or_default();
    let floating = ctx.memory(|m| m.areas().visible_layer_ids());
    seen.0.retain(|layer, _| floating.contains(layer));
    for layer in floating {
        if layer.order != Order::Foreground {
            continue;
        }
        let since = *seen.0.entry(layer).or_insert(now);
        let left = 1.0 - ((now - since) / TIME).clamp(0.0, 1.0) as f32;
        if still || left <= 0.0 {
            continue;
        }
        let up = vec2(0.0, -WAY * left * left);
        ctx.transform_layer_shapes(layer, TSTransform::from_translation(up));
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, seen));
}
