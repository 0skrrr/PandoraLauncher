//! An instance's `icon.png` in the formats that shortcuts on Windows and macOS need.

use std::{io::Cursor, path::Path};

use image::{
    DynamicImage, ImageFormat, RgbaImage,
    imageops::{self, FilterType},
};

/// The biggest size that an .ico can have, and one that macOS has a name for.
const SIZE: u32 = 256;

/// The picture in the middle of a transparent square.
fn square(png: &Path) -> Option<DynamicImage> {
    let picture = image::load_from_memory(&std::fs::read(png).ok()?).ok()?;
    // Small icons are pixel art, which should stay sharp.
    let filter = if picture.width().max(picture.height()) < SIZE {
        FilterType::Nearest
    } else {
        FilterType::Lanczos3
    };
    let picture = picture.resize(SIZE, SIZE, filter);
    let mut square = RgbaImage::new(SIZE, SIZE);
    let (x, y) = ((SIZE - picture.width()) / 2, (SIZE - picture.height()) / 2);
    imageops::overlay(&mut square, &picture, x.into(), y.into());
    Some(square.into())
}

fn encode(png: &Path, format: ImageFormat) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    square(png)?.write_to(&mut Cursor::new(&mut bytes), format).ok()?;
    Some(bytes)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn ico(png: &Path) -> Option<Vec<u8>> {
    encode(png, ImageFormat::Ico)
}

/// An .icns is a list of pictures, each with its kind and length in front. `ic08` is a PNG of 256x256.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn icns(png: &Path) -> Option<Vec<u8>> {
    let picture = encode(png, ImageFormat::Png)?;
    let length = picture.len() as u32 + 8;
    let mut icns = Vec::with_capacity(picture.len() + 16);
    icns.extend(b"icns");
    icns.extend((length + 8).to_be_bytes());
    icns.extend(b"ic08");
    icns.extend(length.to_be_bytes());
    icns.extend(picture);
    Some(icns)
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgba, RgbaImage};

    #[test]
    fn makes_icons_for_windows_and_macos() {
        let dir = std::env::temp_dir().join(format!("pandora-shortcut-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("icon.png");
        RgbaImage::from_pixel(32, 16, Rgba([0, 255, 0, 255])).save(&png).unwrap();

        let ico = image::load_from_memory_with_format(&super::ico(&png).unwrap(), ImageFormat::Ico)
            .unwrap()
            .into_rgba8();
        assert_eq!(ico.dimensions(), (256, 256));
        assert_eq!(ico.get_pixel(128, 128).0, [0, 255, 0, 255]);
        assert_eq!(ico.get_pixel(128, 10).0[3], 0);

        let icns = super::icns(&png).unwrap();
        assert_eq!(&icns[..4], b"icns");
        assert_eq!(u32::from_be_bytes(icns[4..8].try_into().unwrap()) as usize, icns.len());
        assert_eq!(image::load_from_memory(&icns[16..]).unwrap().width(), 256);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
