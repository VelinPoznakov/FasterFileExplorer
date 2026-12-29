//! Frames of HDR videos (P010: ten bits per colour), brought into what an ordinary picture can show. Good enough for a
//! small preview, not a faithful reproduction.
use image::{Rgb, RgbImage};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MFNominalRange_0_255, MFVideoPrimaries_BT2020, MFVideoTransFunc_2084, MFVideoTransFunc_HLG,
};

/// More pixels than this in either direction are skipped rather than converted.
const ENOUGH: u32 = 1920;

#[derive(Clone, Copy, PartialEq)]
enum Curve {
    /// SMPTE 2084, used by HDR10: absolute brightness.
    Pq,
    /// Hybrid log-gamma, used by telephones and television.
    Hlg,
    Usual,
}

pub struct TenBit {
    curve: Curve,
    /// BT.2020 colours; otherwise those of ordinary displays.
    wide: bool,
    /// The full range of numbers is used.
    full: bool,
}

impl TenBit {
    pub fn of(kind: &IMFMediaType) -> Self {
        // SAFETY: plain call.
        let get = |key| unsafe { kind.GetUINT32(key) }.unwrap_or(0) as i32;
        let curve = get(&MF_MT_TRANSFER_FUNCTION);
        Self {
            curve: if curve == MFVideoTransFunc_2084.0 {
                Curve::Pq
            } else if curve == MFVideoTransFunc_HLG.0 {
                Curve::Hlg
            } else {
                Curve::Usual
            },
            wide: get(&MF_MT_VIDEO_PRIMARIES) == MFVideoPrimaries_BT2020.0,
            full: get(&MF_MT_VIDEO_NOMINAL_RANGE) == MFNominalRange_0_255.0,
        }
    }

    /// Light for a colour value of 0..=1; 1.0 is white paper.
    fn light(&self, value: f32) -> f32 {
        let light = match self.curve {
            Curve::Pq => {
                let p = value.powf(1.0 / 78.843_75);
                let nits = ((p - 0.835_937_5).max(0.0) / (18.851_562 - 18.6875 * p))
                    .powf(1.0 / 0.159_301_76)
                    * 10_000.0;
                nits / 203.0
            }
            Curve::Hlg => (value / 0.75).powf(2.2),
            Curve::Usual => return value.powf(2.2),
        };
        // What is brighter than half of white is squeezed into the rest of the range.
        if light <= 0.5 {
            light
        } else {
            1.0 - 0.5 * (-(light - 0.5) / 0.5).exp()
        }
    }

    /// `visible`: left, top, width, height within a frame of `lines` lines, `stride` bytes apart.
    pub fn convert(
        &self,
        data: &[u8],
        stride: usize,
        lines: usize,
        visible: [u32; 4],
    ) -> Option<RgbImage> {
        let [left, top, width, height] = visible;
        let step = (width.max(height) / ENOUGH).max(1);
        // Tables, as the exact computation for each pixel would take longer than decoding.
        let lights: Vec<f32> = (0..1024).map(|i| self.light(i as f32 / 1023.0)).collect();
        let shades: Vec<u8> = (0..4096)
            .map(|i| ((i as f32 / 4095.0).powf(1.0 / 2.2) * 255.0).round() as u8)
            .collect();
        let (red, blue) = if self.wide {
            (1.4746, 1.8814)
        } else {
            (1.5748, 1.8556)
        };
        let (green_u, green_v) = if self.wide {
            (0.164_55, 0.571_35)
        } else {
            (0.187_32, 0.468_12)
        };
        let (black, white, swing) = if self.full {
            (0.0, 1023.0, 1023.0)
        } else {
            (64.0, 876.0, 896.0)
        };
        let sample = |row: &[u8], at: usize| -> Option<f32> {
            Some(f32::from(
                u16::from_le_bytes([*row.get(at * 2)?, *row.get(at * 2 + 1)?]) >> 6,
            ))
        };
        let mut out = RgbImage::new((width / step).max(1), (height / step).max(1));
        for (y, pixels) in out.rows_mut().enumerate() {
            let y = top as usize + y * step as usize;
            // One line of colour for two of brightness, behind all of those.
            let luma = data.get(y * stride..(y + 1) * stride)?;
            let at = lines * stride + y / 2 * stride;
            let chroma = data.get(at..at + stride)?;
            for (x, pixel) in pixels.enumerate() {
                let x = left as usize + x * step as usize;
                let brightness = (sample(luma, x)? - black) / white;
                let u = (sample(chroma, x / 2 * 2)? - 512.0) / swing;
                let v = (sample(chroma, x / 2 * 2 + 1)? - 512.0) / swing;
                let light = |value: f32| lights[(value.clamp(0.0, 1.0) * 1023.0) as usize];
                let r = light(brightness + red * v);
                let g = light(brightness - green_u * u - green_v * v);
                let b = light(brightness + blue * u);
                let (r, g, b) = if self.wide {
                    (
                        1.6605 * r - 0.5876 * g - 0.0728 * b,
                        -0.1246 * r + 1.1329 * g - 0.0083 * b,
                        -0.0182 * r - 0.1006 * g + 1.1187 * b,
                    )
                } else {
                    (r, g, b)
                };
                *pixel = Rgb([r, g, b].map(|c| shades[(c.clamp(0.0, 1.0) * 4095.0) as usize]));
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of one colour, given as ten-bit numbers.
    fn one_colour(ten_bit: &TenBit, y: u16, u: u16, v: u16) -> [u8; 3] {
        let (stride, lines) = (40, 10);
        let mut data = Vec::new();
        for _ in 0..stride / 2 * lines {
            data.extend((y << 6).to_le_bytes());
        }
        for _ in 0..stride / 4 * lines / 2 {
            data.extend((u << 6).to_le_bytes());
            data.extend((v << 6).to_le_bytes());
        }
        let picture = ten_bit
            .convert(&data, stride, lines, [2, 1, 16, 8])
            .unwrap();
        assert_eq!(picture.dimensions(), (16, 8));
        assert!(picture.pixels().all(|p| p == picture.get_pixel(0, 0)));
        assert!(
            ten_bit
                .convert(&data[..data.len() - 1], stride, lines, [0, 0, 16, 10])
                .is_none()
        );
        picture.get_pixel(0, 0).0
    }

    #[test]
    fn colours_and_brightness() {
        for (curve, wide) in [
            (Curve::Usual, false),
            (Curve::Usual, true),
            (Curve::Pq, true),
            (Curve::Hlg, true),
        ] {
            let ten_bit = TenBit {
                curve,
                wide,
                full: false,
            };
            assert_eq!(one_colour(&ten_bit, 64, 512, 512), [0; 3]);
            let mut last = 0;
            for y in (64..=940).step_by(73) {
                let [r, g, b] = one_colour(&ten_bit, y, 512, 512);
                assert!(
                    r.abs_diff(g) < 4 && b.abs_diff(g) < 4,
                    "not grey: {r} {g} {b}"
                );
                assert!(g >= last, "darker again");
                last = g;
            }
            assert!(last > 245, "{last}");
            let [r, g, b] = one_colour(&ten_bit, 400, 450, 800);
            assert!(r > g && r > b, "not red: {r} {g} {b}");
            let [r, g, b] = one_colour(&ten_bit, 300, 800, 450);
            assert!(b > g && b > r, "not blue: {r} {g} {b}");
        }
        let usual = TenBit {
            curve: Curve::Usual,
            wide: false,
            full: true,
        };
        let middle = one_colour(&usual, 512, 512, 512)[0];
        assert!(middle.abs_diff(128) < 4, "{middle}");
    }
}
