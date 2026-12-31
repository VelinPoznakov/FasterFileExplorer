//! Where the blocks of the map go. Pure geometry.
use eframe::egui::{Pos2, Rect, pos2};

/// Divide `area` into one rectangle for each size, with areas in proportion to them and as close to squares as possible
/// (Bruls, Huizing, van Wijk: Squarified Treemaps). Best with the largest size first. Neighbours share their edges exactly.
/// Without a size, or without room, a rectangle is empty.
pub fn squarify(sizes: &[u64], area: Rect) -> Vec<Rect> {
    let start = if area.is_finite() {
        area.min
    } else {
        Pos2::ZERO
    };
    let mut out = vec![Rect::from_min_max(start, start); sizes.len()];
    // Those without a size take no part.
    let some: Vec<usize> = (0..sizes.len()).filter(|&i| sizes[i] > 0).collect();
    let mut left: f64 = some.iter().map(|&i| sizes[i] as f64).sum();
    let (mut x, mut y) = (f64::from(area.left()), f64::from(area.top()));
    let (right, bottom) = (f64::from(area.right()), f64::from(area.bottom()));
    let positive = area.is_finite() && right > x && bottom > y;
    let mut rest = &some[..];
    while !rest.is_empty() && positive {
        let (width, height) = ((right - x).max(0.0), (bottom - y).max(0.0));
        let side = width.min(height);
        // What a size becomes on the screen.
        let scale = width * height / left;
        let (count, row) = best_row(rest.iter().map(|&i| sizes[i] as f64), scale, side);
        let (now, later) = rest.split_at(count);
        let upright = width >= height;
        let thickness = match later {
            // Nothing may be left over by rounding.
            [] => width.max(height),
            _ if side > 0.0 => (row * scale / side).min(width.max(height)),
            _ => 0.0,
        };
        let mut done = 0.0;
        for &i in now {
            let from = side * (done / row);
            done += sizes[i] as f64;
            let to = side * (done / row).min(1.0);
            let (min, max) = if upright {
                ((x, y + from), (x + thickness, y + to))
            } else {
                ((x + from, y), (x + to, y + thickness))
            };
            let point = |(x, y): (f64, f64)| area.clamp(pos2(x as f32, y as f32));
            out[i] = Rect::from_min_max(point(min), point(max));
        }
        if upright {
            x += thickness;
        } else {
            y += thickness;
        }
        left -= row;
        rest = later;
    }
    out
}

/// How many of the sizes make the best row along a side of this length, and their sum.
fn best_row(sizes: impl Iterator<Item = f64>, scale: f64, side: f64) -> (usize, f64) {
    let (mut count, mut sum) = (0, 0.0);
    let (mut least, mut most) = (f64::INFINITY, 0.0f64);
    let mut worst = f64::INFINITY;
    for size in sizes {
        let next = sum + size;
        (least, most) = (least.min(size), most.max(size));
        // The most stretched rectangle in the row: how many times longer than wide.
        let square = side * side / scale;
        let ratio = (square * most / (next * next)).max(next * next / (square * least));
        if count > 0 && (ratio.is_nan() || ratio > worst) {
            break;
        }
        (count, sum, worst) = (count + 1, next, ratio);
    }
    (count, sum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::vec2;

    const AREA: Rect = Rect {
        min: pos2(10.0, 20.0),
        max: pos2(610.0, 420.0),
    };

    fn check(sizes: &[u64], area: Rect) -> Vec<Rect> {
        let rects = squarify(sizes, area);
        assert_eq!(rects.len(), sizes.len());
        let total: f64 = sizes.iter().map(|&s| s as f64).sum();
        let whole = f64::from(area.width()) * f64::from(area.height());
        // Edges are rounded to the numbers the screen is measured in.
        let grain = f64::from(area.right().abs().max(area.bottom().abs())) * 1e-6;
        let slack = f64::from(area.width() + area.height()) * grain + 1e-6;
        for (rect, &size) in rects.iter().zip(sizes) {
            assert!(rect.is_finite() && !rect.any_nan(), "{rect:?}");
            assert!(!rect.is_negative() && area.contains_rect(*rect), "{rect:?}");
            let expected = whole * size as f64 / total;
            let found = f64::from(rect.width()) * f64::from(rect.height());
            assert!(
                (found - expected).abs() <= slack,
                "{found} instead of {expected} for {size} in {area:?}"
            );
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[..i] {
                let common = a.intersect(*b);
                assert!(
                    common.width() <= 0.0 || common.height() <= 0.0,
                    "{a:?} {b:?}"
                );
            }
        }
        rects
    }

    #[test]
    fn areas_are_proportional_and_nothing_overlaps() {
        check(&[6, 6, 4, 3, 2, 2, 1], AREA);
        check(&[1], AREA);
        check(&[u64::MAX, u64::MAX, 1 << 62], AREA);
        check(&[1 << 50, 3, 2, 1], AREA);
        let mut state = 1u64;
        let mut random = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            state >> 33
        };
        for round in 0..200 {
            let count = 1 + random() % 120;
            // Like files: a few are very much larger than most.
            let mut sizes: Vec<u64> = (0..count).map(|_| random() >> (random() % 31)).collect();
            if round % 4 > 0 {
                sizes.sort_unstable_by_key(|&s| std::cmp::Reverse(s));
            }
            sizes[0] += 1;
            let size = vec2(
                1.0 + (random() % 2000) as f32,
                1.0 + (random() % 1200) as f32,
            );
            check(&sizes, Rect::from_min_size(pos2(31.5, 7.25), size));
        }
    }

    #[test]
    fn blocks_are_nearly_square() {
        let ratio = |r: &Rect| r.aspect_ratio().max(1.0 / r.aspect_ratio());
        assert!(check(&[1; 24], AREA).iter().all(|r| ratio(r) < 1.6));
        let sizes: Vec<u64> = (1..60).rev().collect();
        assert!(check(&sizes, AREA).iter().all(|r| ratio(r) < 4.0));
    }

    #[test]
    fn nothing_and_empty_sizes_are_fine() {
        assert!(squarify(&[], AREA).is_empty());
        for rect in squarify(&[0, 0], AREA) {
            assert_eq!(rect.area(), 0.0);
        }
        let rects = check(&[0, 5, 0, 5, 0], AREA);
        assert!(rects[1].area() > 0.0 && rects[2].area() == 0.0);
        for area in [
            Rect::from_min_size(AREA.min, vec2(0.0, 50.0)),
            Rect::from_min_size(AREA.min, vec2(50.0, 0.0)),
            Rect::from_min_size(AREA.min, vec2(-5.0, 50.0)),
            Rect::NOTHING,
            Rect::EVERYTHING,
            Rect::NAN,
        ] {
            for rect in squarify(&[3, 2, 0], area) {
                assert_eq!(rect.size(), vec2(0.0, 0.0), "{area:?}");
            }
        }
    }
}
