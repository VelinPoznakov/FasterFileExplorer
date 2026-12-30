//! Our own icons for files, folders, drives and places. The pictures are part of the program; each is scaled once to exactly the
//! size it is drawn in and then kept as a texture.
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use fx_core::ops::Wake;
use std::collections::HashMap;
use std::time::{Duration, Instant};

macro_rules! pictures {
    ($($name:ident $file:literal)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Pic { $($name),* }
        impl Pic {
            /// (detailed, 256 px; simplified, 96 px)
            fn files(self) -> (&'static [u8], &'static [u8]) {
                match self {
                    $(Self::$name => (
                        include_bytes!(concat!("../assets/icons/", $file, ".png")),
                        include_bytes!(concat!("../assets/icons/", $file, "-s.png")),
                    )),*
                }
            }
            #[cfg(test)]
            const ALL: &'static [Pic] = &[$(Pic::$name),*];
        }
    };
}

pictures! {
    App "app"
    Archive "archive"
    Audio "audio"
    Cloud "cloud"
    Code "code"
    Computer "computer"
    Config "config"
    Data "data"
    Disk "disk"
    Document "document"
    DriveUsb "drive-usb"
    Drive "drive"
    File "file"
    Desktop "folder-desktop"
    Documents "folder-documents"
    Downloads "folder-downloads"
    Music "folder-music"
    Pictures "folder-pictures"
    Videos "folder-videos"
    Folder "folder"
    Font "font"
    Home "home"
    Image "image"
    Link "link"
    Lock "lock"
    Mail "mail"
    Network "network"
    Pdf "pdf"
    RecycleEmpty "recycle-empty"
    RecycleFull "recycle-full"
    Server "server"
    Sheet "sheet"
    Slides "slides"
    Text "text"
    Video "video"
    Web "web"
}

/// Up to this edge length (in points) the simplified pictures are used.
const SIMPLE_UP_TO: f32 = 24.0;
/// Time per frame for preparing pictures at once. A small one takes about 0.2 ms, so that the first frame has all it needs;
/// whatever does not fit is prepared by a worker.
const PER_FRAME: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    pic: Pic,
    /// Edge of the picture itself.
    px: u32,
    simple: bool,
    /// With a light outline of this width around it.
    outline: u32,
}

type Done = (Key, Option<ColorImage>);

pub struct Pictures {
    ready: HashMap<Key, Option<TextureHandle>>,
    spent: Duration,
    ppp: f32,
    ctx: egui::Context,
    wake: Wake,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

impl Pictures {
    pub fn new(ctx: &egui::Context, wake: Wake) -> Self {
        let (tx, rx) = unbounded();
        Self {
            ready: HashMap::new(),
            spent: Duration::ZERO,
            ppp: 1.0,
            ctx: ctx.clone(),
            wake,
            tx,
            rx,
        }
    }

    /// Once per frame.
    pub fn begin_frame(&mut self, ctx: &egui::Context) {
        self.spent = Duration::ZERO;
        let ppp = ctx.pixels_per_point();
        if ppp != self.ppp {
            // Another monitor or zoom: none of the sizes will be used again.
            self.ppp = ppp;
            self.ready.clear();
        }
        while let Ok((key, image)) = self.rx.try_recv() {
            let texture = image.map(|i| self.upload(i));
            self.ready.insert(key, texture);
        }
    }

    pub fn forget(&mut self) {
        self.ready.clear();
    }

    fn upload(&self, image: ColorImage) -> TextureHandle {
        self.ctx
            .load_texture("picture", image, TextureOptions::LINEAR)
    }

    /// The picture with an edge of `px` physical pixels; an unsharp one while a worker prepares it.
    pub fn get(&mut self, pic: Pic, px: u32) -> Option<TextureHandle> {
        self.request(pic, px, 0)
    }

    /// For the blue background of selected items, on which blue folders would hardly be seen: with a light outline, which
    /// makes the texture a little larger than `px`.
    pub fn outlined(&mut self, pic: Pic, px: u32) -> Option<TextureHandle> {
        self.request(pic, px, outline_width(px))
    }

    fn request(&mut self, pic: Pic, px: u32, outline: u32) -> Option<TextureHandle> {
        let px = px.clamp(1, 512);
        let simple = px as f32 <= SIMPLE_UP_TO * self.ppp + 0.5;
        let key = Key {
            pic,
            px,
            simple,
            outline,
        };
        if let Some(known) = self.ready.get(&key) {
            return known.clone();
        }
        if self.spent < PER_FRAME && px <= 160 {
            let begin = Instant::now();
            let texture = render(key).map(|i| self.upload(i));
            self.spent += begin.elapsed();
            self.ready.insert(key, texture.clone());
            return texture;
        }
        // Asked for only once: the stand-in stays until the right one arrives.
        let texture = stand_in(key).map(|i| self.upload(i));
        self.ready.insert(key, texture.clone());
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        rayon::spawn(move || {
            if tx.send((key, render(key))).is_ok() {
                wake();
            }
        });
        texture
    }
}

/// Physical pixels.
pub fn outline_width(px: u32) -> u32 {
    (px as f32 * 0.035).round().max(1.0) as u32
}

fn render(key: Key) -> Option<ColorImage> {
    let (detailed, small) = key.pic.files();
    let png = if key.simple { small } else { detailed };
    let source = eframe::icon_data::from_png_bytes(png).ok()?;
    let image = resize(&source.rgba, source.width as usize, key.px as usize);
    Some(match key.outline {
        0 => image,
        width => outline(&image, width as usize),
    })
}

/// Something to draw at once: the picture from a small one, in the right size but unsharp. Takes a fraction of the time.
fn stand_in(key: Key) -> Option<ColorImage> {
    let small = render(Key {
        px: key.px.min(32),
        simple: true,
        outline: 0,
        ..key
    })?;
    Some(enlarge(&small, key.px as usize, key.outline as usize))
}

/// Linear interpolation, with an empty border.
fn enlarge(image: &ColorImage, to: usize, border: usize) -> ColorImage {
    let from = image.width();
    // The two neighbours of a target pixel, and how much of 256 the second one counts.
    let near: Vec<(usize, usize, u32)> = (0..to)
        .map(|i| {
            let at = ((i as f32 + 0.5) * from as f32 / to as f32 - 0.5).max(0.0);
            let first = (at as usize).min(from - 1);
            let share = ((at - first as f32) * 256.0) as u32;
            (first, (first + 1).min(from - 1), share)
        })
        .collect();
    let mix = |a: Color32, b: Color32, share: u32| {
        let (a, b) = (a.to_array(), b.to_array());
        let c = |i: usize| ((u32::from(a[i]) * (256 - share) + u32::from(b[i]) * share) >> 8) as u8;
        Color32::from_rgba_premultiplied(c(0), c(1), c(2), c(3))
    };
    let edge = to + 2 * border;
    let mut out = vec![Color32::TRANSPARENT; edge * edge];
    let source = image.pixels();
    for (y, &(up, down, low)) in near.iter().enumerate() {
        let (up, down) = (&source[up * from..][..from], &source[down * from..][..from]);
        let row: Vec<Color32> = up.iter().zip(down).map(|(a, b)| mix(*a, *b, low)).collect();
        let start = (y + border) * edge + border;
        for (pixel, &(left, right, share)) in out[start..][..to].iter_mut().zip(&near) {
            *pixel = mix(row[left], row[right], share);
        }
    }
    ColorImage::new([edge, edge], out)
}

/// The picture on a light shape that is `width` pixels larger on every side.
fn outline(image: &ColorImage, width: usize) -> ColorImage {
    let from = image.width();
    let to = from + 2 * width;
    let alpha = |x: isize, y: isize| -> f32 {
        let inside = |v: isize| usize::try_from(v).ok().filter(|v| *v < from);
        match (inside(x), inside(y)) {
            (Some(x), Some(y)) => f32::from(image.pixels()[y * from + x].a()),
            _ => 0.0,
        }
    };
    let reach = width as isize;
    // A round brush with a soft edge.
    let brush: Vec<(isize, isize, f32)> = (-reach..=reach)
        .flat_map(|y| (-reach..=reach).map(move |x| (x, y)))
        .map(|(x, y)| {
            let far = ((x * x + y * y) as f32).sqrt();
            (x, y, (width as f32 + 1.0 - far).clamp(0.0, 1.0))
        })
        .filter(|(.., weight)| *weight > 0.0)
        .collect();
    let mut out = Vec::with_capacity(to * to * 4);
    for y in 0..to as isize {
        for x in 0..to as isize {
            let (x, y) = (x - reach, y - reach);
            let shape = brush
                .iter()
                .map(|(dx, dy, weight)| alpha(x + dx, y + dy) * weight)
                .fold(0.0, f32::max);
            let own = match alpha(x, y) {
                a if a > 0.0 => image.pixels()[y as usize * from + x as usize].to_array(),
                _ => [0; 4],
            };
            let light = shape * (1.0 - f32::from(own[3]) / 255.0);
            out.extend(own.map(|c| (f32::from(c) + light).round().min(255.0) as u8));
        }
    }
    ColorImage::from_rgba_premultiplied([to, to], &out)
}

/// Lanczos-3 weights for reducing (or enlarging) a row of `from` pixels to `to`: first source pixel and weights per target.
fn weights(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = from as f32 / to as f32;
    let stretch = ratio.max(1.0);
    let reach = 3.0 * stretch;
    let sinc = |x: f32| {
        let x = x * std::f32::consts::PI;
        if x.abs() < 1e-4 { 1.0 } else { x.sin() / x }
    };
    (0..to)
        .map(|i| {
            let center = (i as f32 + 0.5) * ratio;
            let first = (center - reach).floor().max(0.0) as usize;
            let last = ((center + reach).ceil() as usize).min(from);
            let weight = |s: usize| {
                let x = (s as f32 + 0.5 - center) / stretch;
                if x.abs() < 3.0 {
                    sinc(x) * sinc(x / 3.0)
                } else {
                    0.0
                }
            };
            let mut w: Vec<f32> = (first..last).map(weight).collect();
            let sum: f32 = w.iter().sum();
            w.iter_mut().for_each(|v| *v /= sum);
            (first, w)
        })
        .collect()
}

/// Scale a square picture. Works on premultiplied colours, so that transparent pixels do not leave dark or light fringes.
fn resize(rgba: &[u8], from: usize, to: usize) -> ColorImage {
    let source: Vec<[f32; 4]> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = f32::from(p[3]) / 255.0;
            [
                f32::from(p[0]) * a,
                f32::from(p[1]) * a,
                f32::from(p[2]) * a,
                f32::from(p[3]),
            ]
        })
        .collect();
    let weights = weights(from, to);
    let blend = |pixels: &mut dyn Iterator<Item = [f32; 4]>, w: &[f32]| {
        let mut sum = [0.0f32; 4];
        for (p, w) in pixels.zip(w) {
            for (s, c) in sum.iter_mut().zip(p) {
                *s += c * w;
            }
        }
        sum
    };
    let mut wide = Vec::with_capacity(from * to);
    for row in source.chunks_exact(from) {
        for (first, w) in &weights {
            wide.push(blend(&mut row[*first..].iter().copied(), w));
        }
    }
    let mut out = Vec::with_capacity(to * to * 4);
    for (first, w) in &weights {
        for x in 0..to {
            let p = blend(&mut wide[first * to + x..].iter().step_by(to).copied(), w);
            // The filter overshoots a little; a premultiplied colour must not exceed its alpha.
            let a = p[3].clamp(0.0, 255.0);
            out.extend([p[0], p[1], p[2]].map(|c| c.clamp(0.0, a).round() as u8));
            out.push(a.round() as u8);
        }
    }
    ColorImage::from_rgba_premultiplied([to, to], &out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pic: Pic, px: u32, simple: bool) -> Key {
        Key {
            pic,
            px,
            simple,
            outline: 0,
        }
    }

    /// On a busy PC, and for the largest icons always, the picture in the right size comes some frames later.
    #[test]
    fn nothing_is_blank_while_a_picture_is_prepared() {
        let ctx = egui::Context::default();
        let mut pictures = Pictures::new(&ctx, std::sync::Arc::new(|| {}));
        for (px, outlined) in [(48, false), (48, true), (256, false), (256, true)] {
            for pic in [Pic::Folder, Pic::Text] {
                // This frame has no time left.
                pictures.spent = PER_FRAME;
                let mut get = || match outlined {
                    true => pictures.outlined(pic, px),
                    false => pictures.get(pic, px),
                };
                assert!(get().is_some(), "{pic:?} {px} {outlined}");
            }
        }
        // The right ones take over as soon as they are there.
        let stand_ins = (
            pictures.get(Pic::Folder, 256).unwrap().id(),
            pictures.outlined(Pic::Folder, 256).unwrap().id(),
        );
        let begin = Instant::now();
        loop {
            pictures.begin_frame(&ctx);
            pictures.spent = PER_FRAME;
            let plain = pictures.get(Pic::Folder, 256).unwrap().id();
            let around = pictures.outlined(Pic::Folder, 256).unwrap().id();
            if plain != stand_ins.0 && around != stand_ins.1 {
                break;
            }
            assert!(begin.elapsed().as_secs() < 20);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stand_ins_have_the_size_and_look_of_the_right_picture() {
        for (px, outline) in [(20, 0), (48, 2), (256, 9)] {
            let key = Key {
                pic: Pic::Folder,
                px,
                simple: false,
                outline,
            };
            let (rough, right) = (stand_in(key).unwrap(), render(key).unwrap());
            assert_eq!(rough.resolution(), right.resolution());
            let middle = right.pixels().len() / 2 + right.width() / 2;
            let (a, b) = (rough.pixels()[middle], right.pixels()[middle]);
            let far = |a: u8, b: u8| a.abs_diff(b) > 40;
            assert!(!far(a.r(), b.r()) && !far(a.b(), b.b()), "{a:?} {b:?}");
            assert!(rough.pixels().iter().all(|p| p.r() <= p.a()));
        }
    }

    #[test]
    fn the_outline_surrounds_the_picture() {
        let plain = render(key(Pic::Folder, 22, true)).unwrap();
        let image = outline(&plain, 1);
        assert_eq!(image.resolution(), [24, 24]);
        // No blue of the folder has that much red.
        let light = |i: &ColorImage| i.pixels().iter().filter(|p| p.r() > 140).count();
        assert_eq!(light(&plain), 0);
        assert!(light(&image) > 30, "{}", light(&image));
        // The picture itself is unchanged.
        assert_eq!(image.pixels()[12 * 24 + 12], plain.pixels()[11 * 22 + 11]);
    }

    #[test]
    fn every_picture_can_be_drawn_in_every_size() {
        for &pic in Pic::ALL {
            for (px, simple) in [(16, true), (22, true), (33, true), (48, false), (96, false)] {
                let image = render(key(pic, px, simple)).unwrap_or_else(|| panic!("{pic:?}"));
                assert_eq!(image.resolution(), [px as usize; 2]);
                let solid = image.pixels().iter().filter(|p| p.a() > 200).count();
                let share = solid as f32 / (px * px) as f32;
                assert!((0.1..0.95).contains(&share), "{pic:?} {px}: {share}");
            }
        }
    }

    #[test]
    fn scaling_keeps_colours_and_leaves_no_fringe() {
        // Left half opaque blue, right half transparent white.
        let n = 64;
        let mut rgba = Vec::new();
        for i in 0..n * n {
            rgba.extend(if i % n < n / 2 {
                [20, 90, 200, 255]
            } else {
                [255, 255, 255, 0]
            });
        }
        let small = resize(&rgba, n, 16);
        let at = |x: usize| small.pixels()[8 * 16 + x];
        assert_eq!(at(2).to_array(), [20, 90, 200, 255]);
        assert_eq!(at(14).to_array(), [0, 0, 0, 0]);
        for p in small.pixels() {
            let [r, g, b, a] = p.to_array();
            assert!(r <= a && g <= a && b <= a);
            assert!(r < 30, "white must not bleed in: {p:?}");
        }
    }
}
