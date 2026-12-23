//! Turns the picture that the user picks as an icon into the PNG that instances keep.

use std::io::Cursor;

use gpui::{DevicePixels, SvgRenderer, SvgSize, size};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage, imageops::FilterType};

/// Icons are drawn at 64, but shortcuts and sharp screens use more. Bigger only makes files bigger.
const MAX_SIZE: u32 = 512;

/// `None` if `bytes` isn't a picture. A PNG that isn't too big stays as it is.
pub fn to_png(bytes: Vec<u8>, svg_renderer: &SvgRenderer) -> Option<Vec<u8>> {
    let mut picture = match image::guess_format(&bytes) {
        Ok(_) => read(&bytes)?,
        Err(_) => read_svg(&bytes, svg_renderer)?,
    };
    let too_big = picture.width().max(picture.height()) > MAX_SIZE;
    if too_big {
        picture = picture.resize(MAX_SIZE, MAX_SIZE, FilterType::Lanczos3);
    } else if matches!(image::guess_format(&bytes), Ok(ImageFormat::Png)) {
        return Some(bytes);
    }
    let mut png = Vec::new();
    picture.into_rgba8().write_to(&mut Cursor::new(&mut png), ImageFormat::Png).ok()?;
    Some(png)
}

fn read(bytes: &[u8]) -> Option<DynamicImage> {
    let mut decoder = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.into_decoder().ok()?;
    // Phones save photos sideways, with a note of how to turn them.
    let orientation = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    Some(picture)
}

fn read_svg(bytes: &[u8], svg_renderer: &SvgRenderer) -> Option<DynamicImage> {
    let svg = svg_renderer.parse_svg(bytes).ok()?;
    let side = DevicePixels(MAX_SIZE as i32);
    let drawn = svg_renderer.render_parsed(&svg, SvgSize::Size(size(side, side))).ok()?;
    let size = drawn.size(0);
    let mut pixels = drawn.as_bytes(0)?.to_vec();
    for bgra in pixels.chunks_exact_mut(4) {
        bgra.swap(0, 2);
    }
    RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, pixels).map(Into::into)
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, sync::Arc};

    use gpui::SvgRenderer;
    use image::{ImageFormat, Rgb, RgbImage};

    use super::to_png;

    fn convert(bytes: Vec<u8>) -> Option<image::RgbaImage> {
        let png = to_png(bytes, &SvgRenderer::new(Arc::new(())))?;
        assert_eq!(image::guess_format(&png).unwrap(), ImageFormat::Png);
        Some(image::load_from_memory(&png).unwrap().into_rgba8())
    }

    #[test]
    fn makes_a_png_of_every_kind_of_picture() {
        let red = RgbImage::from_pixel(1024, 512, Rgb([255, 0, 0]));
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            let mut bytes = Vec::new();
            red.write_to(&mut Cursor::new(&mut bytes), format).unwrap();
            let png = convert(bytes).unwrap();
            assert_eq!(png.dimensions(), (512, 256));
            assert!(png.get_pixel(100, 100).0[0] > 250 && png.get_pixel(100, 100).0[2] < 5);
        }

        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="8" fill="#ff0000"/></svg>"##;
        let png = convert(svg.into()).unwrap();
        assert_eq!(png.dimensions(), (512, 512));
        assert_eq!(png.get_pixel(10, 10).0, [255, 0, 0, 255]);
        assert_eq!(png.get_pixel(500, 10).0[3], 0);

        assert!(convert(b"just text".to_vec()).is_none());
    }
}
