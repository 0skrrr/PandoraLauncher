//! Colours of the skin editor: hue, saturation and brightness, and the shades skins are drawn with.

use image::RgbaImage;
use rustc_hash::FxHashMap;

pub type Color = [u8; 4];

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Hsv {
    /// 0 to 360.
    pub hue: f32,
    /// 0 to 1.
    pub saturation: f32,
    pub value: f32,
}

impl Hsv {
    pub fn of(color: Color) -> Self {
        let [r, g, b] = [color[0], color[1], color[2]].map(|channel| channel as f32 / 255.0);
        let max = r.max(g).max(b);
        let range = max - r.min(g).min(b);
        let hue = if range == 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / range).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / range + 2.0)
        } else {
            60.0 * ((r - g) / range + 4.0)
        };
        Self {
            hue,
            saturation: if max == 0.0 { 0.0 } else { range / max },
            value: max,
        }
    }

    pub fn color(self, alpha: u8) -> Color {
        let sector = self.hue.rem_euclid(360.0) / 60.0;
        let chroma = self.value * self.saturation;
        let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
        let (r, g, b) = match sector as u32 {
            0 => (chroma, second, 0.0),
            1 => (second, chroma, 0.0),
            2 => (0.0, chroma, second),
            3 => (0.0, second, chroma),
            4 => (second, 0.0, chroma),
            _ => (chroma, 0.0, second),
        };
        let rest = self.value - chroma;
        let channel = |value: f32| ((value + rest) * 255.0).round().clamp(0.0, 255.0) as u8;
        [channel(r), channel(g), channel(b), alpha]
    }
}

/// A lighter (`steps` above 0) or darker shade. With `shift_hue` shadows get a bit bluer and lights a bit yellower,
/// which looks less flat than only mixing in black or white.
pub fn shade(color: Color, steps: f32, shift_hue: bool) -> Color {
    let mut hsv = Hsv::of(color);
    hsv.value = (hsv.value + steps * 0.06).clamp(0.02, 1.0);
    if shift_hue && hsv.saturation > 0.0 {
        let to = if steps < 0.0 { 250.0 } else { 55.0 };
        // The short way around.
        let way = (to - hsv.hue + 540.0).rem_euclid(360.0) - 180.0;
        hsv.hue += way.clamp(-4.0 * steps.abs(), 4.0 * steps.abs());
        hsv.saturation = (hsv.saturation - steps * 0.03).clamp(0.0, 1.0);
    } else if steps > 0.0 && hsv.value >= 1.0 {
        // Already as bright as it gets.
        hsv.saturation = (hsv.saturation - steps * 0.06).max(0.0);
    }
    hsv.color(color[3])
}

/// Five shades to draw with, from dark to light, the colour itself in the middle.
pub fn shades(color: Color) -> [Color; 5] {
    [-4.0, -2.0, 0.0, 2.0, 4.0].map(|steps| if steps == 0.0 { color } else { shade(color, steps, true) })
}

/// Changes to all colours of a layer. The differences between its colours stay.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Adjustment {
    /// Degrees.
    pub hue: f32,
    /// -1 to 1.
    pub saturation: f32,
    pub brightness: f32,
}

impl Adjustment {
    pub fn apply(self, color: Color) -> Color {
        let mut hsv = Hsv::of(color);
        hsv.hue += self.hue;
        // Grey has no hue to turn up, so it takes the one that was chosen.
        hsv.saturation = if self.saturation <= 0.0 {
            hsv.saturation * (1.0 + self.saturation)
        } else {
            hsv.saturation + (1.0 - hsv.saturation) * self.saturation
        };
        hsv.value = if self.brightness <= 0.0 {
            hsv.value * (1.0 + self.brightness)
        } else {
            hsv.value + (1.0 - hsv.value) * self.brightness
        };
        hsv.color(color[3])
    }
}

/// The most used colours, sorted by hue.
pub fn palette(image: &RgbaImage, count: usize) -> Vec<Color> {
    let mut colors = FxHashMap::<Color, usize>::default();
    for pixel in image.pixels().filter(|pixel| pixel[3] > 0) {
        *colors.entry(pixel.0).or_default() += 1;
    }
    let mut colors: Vec<_> = colors.into_iter().collect();
    colors.sort_by_key(|(color, count)| (std::cmp::Reverse(*count), *color));
    let mut colors: Vec<_> = colors.into_iter().take(count).map(|(color, _)| color).collect();
    colors.sort_by_key(|color| {
        let hsv = Hsv::of(*color);
        // Greys first, then in steps of hue from dark to light.
        let hue = if hsv.saturation < 0.12 {
            0
        } else {
            1 + (hsv.hue / 20.0) as u32
        };
        (hue, (hsv.value * 1000.0) as u32, *color)
    });
    colors
}

pub fn parse_hex(text: &str) -> Option<Color> {
    let text = text.trim().trim_start_matches('#');
    let mut color = [255; 4];
    match text.len() {
        6 | 8 => hex::decode_to_slice(text, &mut color[..text.len() / 2]).ok()?,
        3 if text.is_ascii() => {
            let long: String = text.chars().flat_map(|digit| [digit, digit]).collect();
            hex::decode_to_slice(long, &mut color[..3]).ok()?;
        },
        _ => return None,
    }
    Some(color)
}

pub fn to_hex(color: Color) -> String {
    format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_survive_the_way_through_hsv() {
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(51) {
                    let color = [r as u8, g as u8, b as u8, 200];
                    assert_eq!(Hsv::of(color).color(200), color);
                    assert_eq!(Adjustment::default().apply(color), color);
                }
            }
        }
    }

    #[test]
    fn shades_go_from_dark_to_light() {
        for color in [
            [200, 40, 40, 255],
            [40, 90, 200, 255],
            [128, 128, 128, 255],
            [30, 160, 60, 255],
        ] {
            let values = shades(color).map(|shade| Hsv::of(shade).value);
            assert!(values.is_sorted(), "{values:?}");
            assert_eq!(shades(color)[2], color);
        }
        // Red shadows go towards purple, not towards yellow.
        assert!(Hsv::of(shade([200, 40, 40, 255], -3.0, true)).hue > 300.0);
        // White can't get lighter, black can't get darker than almost black.
        assert_eq!(shade([255, 255, 255, 255], 4.0, true), [255, 255, 255, 255]);
    }

    #[test]
    fn hex_colors() {
        assert_eq!(parse_hex("#ff8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_hex(" f80 "), Some([255, 136, 0, 255]));
        assert_eq!(parse_hex("ff800080"), Some([255, 128, 0, 128]));
        assert_eq!((parse_hex("ff80"), parse_hex("nothex"), parse_hex("€")), (None, None, None));
        assert_eq!(to_hex([255, 128, 0, 255]), "#FF8000");
    }
}
