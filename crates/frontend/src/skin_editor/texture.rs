//! Skin files: old ones, classic and slim arms, and the pieces a skin part can have.

use std::io::Cursor;

use image::{ImageFormat, Rgba, RgbaImage};
use schema::minecraft_profile::SkinVariant;

use crate::skin_renderer::edit::{Face, Layout, Limb, SIZE, Texel, faces, position, texel};

pub const EMPTY: Rgba<u8> = Rgba([0; 4]);

pub fn get(image: &RgbaImage, texel: Texel) -> Rgba<u8> {
    let (x, y) = position(texel);
    *image.get_pixel(x, y)
}

pub fn set(image: &mut RgbaImage, texel: Texel, color: Rgba<u8>) {
    let (x, y) = position(texel);
    image.put_pixel(x, y, color);
}

pub fn empty() -> RgbaImage {
    RgbaImage::new(SIZE, SIZE)
}

/// Reads a skin or a skin part. Old skins without a left arm and leg get them.
pub fn read(png: &[u8]) -> Option<RgbaImage> {
    let mut image = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?.into_rgba8();
    match image.dimensions() {
        (SIZE, SIZE) => Some(image),
        (SIZE, 32) => {
            // Without transparency the hat is one colour, and the game leaves it out.
            let no_hat = (32..64).all(|x| (0..32).all(|y| image.get_pixel(x, y)[3] >= 128));
            let mut skin = empty();
            image::imageops::replace(&mut skin, &image, 0, 0);
            image = skin;
            let layout = Layout::new(false);
            for face in &layout.faces {
                for texel in face.texels() {
                    if no_hat && face.outer && face.limb == Limb::Head {
                        set(&mut image, texel, EMPTY);
                    } else if !face.outer && matches!(face.limb, Limb::LeftArm | Limb::LeftLeg) {
                        let color = layout.mirrored(texel).map_or(EMPTY, |right| get(&image, right));
                        set(&mut image, texel, color);
                    }
                }
            }
            Some(image)
        },
        _ => None,
    }
}

pub fn write(image: &RgbaImage) -> Vec<u8> {
    let mut png = Vec::new();
    // Writing to memory can't fail.
    _ = image.write_to(&mut Cursor::new(&mut png), ImageFormat::Png);
    png
}

pub fn is_slim(variant: SkinVariant) -> bool {
    variant == SkinVariant::Slim
}

/// Whether the arms of a skin part are slim ones, which only take up three quarters of their place.
pub fn part_is_slim(part: &RgbaImage) -> bool {
    // The right arm, its sleeve, the left arm and its sleeve.
    let has = |columns: std::ops::Range<u32>| {
        [(40, 20), (40, 36), (32, 52), (48, 52)]
            .into_iter()
            .any(|(x, y)| columns.clone().any(|column| (y..y + 12).any(|y| part.get_pixel(x + column, y)[3] > 0)))
    };
    has(11..14) && !has(14..16)
}

/// Gives classic arms to a skin with slim ones, or the other way around.
pub fn convert_arms(image: &RgbaImage, to_slim: bool) -> RgbaImage {
    let (from, to) = (faces(!to_slim), faces(to_slim));
    let mut result = image.clone();
    for face in from.iter().filter(|face| face.limb.is_arm()) {
        face.texels().for_each(|texel| set(&mut result, texel, EMPTY));
    }
    for (from, to) in from.iter().zip(&to).filter(|(from, _)| from.limb.is_arm()) {
        for column in 0..to.width {
            // Slim arms leave out a column in the middle, so the edges stay. Classic ones have it twice.
            let source = match (from.width, to.width) {
                (4, 3) => [0, 1, 3][column as usize],
                (3, 4) => [0, 1, 1, 2][column as usize],
                _ => column,
            };
            for row in 0..to.height {
                result.put_pixel(to.x + column, to.y + row, *image.get_pixel(from.x + source, from.y + row));
            }
        }
    }
    result
}

/// What a skin part can be made of. Both arms belong together, and so do the legs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    Hat,
    Head,
    Jacket,
    Body,
    Sleeves,
    Arms,
    Trousers,
    Legs,
}

impl Piece {
    pub const ALL: [Self; 8] = [
        Self::Hat,
        Self::Head,
        Self::Jacket,
        Self::Body,
        Self::Sleeves,
        Self::Arms,
        Self::Trousers,
        Self::Legs,
    ];

    pub fn of(face: &Face) -> Self {
        match (face.limb, face.outer) {
            (Limb::Head, true) => Self::Hat,
            (Limb::Head, false) => Self::Head,
            (Limb::Body, true) => Self::Jacket,
            (Limb::Body, false) => Self::Body,
            (Limb::RightArm | Limb::LeftArm, true) => Self::Sleeves,
            (Limb::RightArm | Limb::LeftArm, false) => Self::Arms,
            (Limb::RightLeg | Limb::LeftLeg, true) => Self::Trousers,
            (Limb::RightLeg | Limb::LeftLeg, false) => Self::Legs,
        }
    }

    pub fn is_outer(self) -> bool {
        matches!(self, Self::Hat | Self::Jacket | Self::Sleeves | Self::Trousers)
    }

    /// The ones that have anything in them.
    pub fn in_image(image: &RgbaImage, layout: &Layout) -> Vec<Self> {
        let has = |piece| {
            layout
                .faces
                .iter()
                .any(|face| Self::of(face) == piece && face.texels().any(|texel| get(image, texel)[3] > 0))
        };
        Self::ALL.into_iter().filter(|piece| has(*piece)).collect()
    }
}

/// Only these pieces of a skin, and of them only the selected pixels if there are any.
pub fn cut_out(image: &RgbaImage, layout: &Layout, pieces: &[Piece], selected: Option<&[bool]>) -> RgbaImage {
    let mut part = empty();
    for face in layout.faces.iter().filter(|face| pieces.contains(&Piece::of(face))) {
        for texel in face.texels().filter(|texel| selected.is_none_or(|selected| selected[*texel as usize])) {
            set(&mut part, texel, get(image, texel));
        }
    }
    part
}

pub fn is_empty(image: &RgbaImage) -> bool {
    image.pixels().all(|pixel| pixel[3] == 0)
}

/// Whether it's a skin and not a part of one: its body has no holes.
pub fn is_whole_skin(image: &RgbaImage) -> bool {
    // All of these are on slim arms too.
    faces(true)
        .iter()
        .filter(|face| !face.outer)
        .all(|face| face.texels().all(|texel| get(image, texel)[3] > 0))
}

/// A part on a grey player, to show what it looks like.
pub fn on_mannequin(part: &RgbaImage, slim: bool) -> RgbaImage {
    let mut skin = part.clone();
    for face in faces(slim).iter().filter(|face| !face.outer) {
        for texel in face.texels() {
            let mut color = Rgba([118, 118, 124, 255]);
            crate::skin_renderer::edit::blend(&mut color, get(part, texel).0);
            set(&mut skin, texel, color);
        }
    }
    skin
}

/// A plain player to start a new skin with.
pub fn blank(slim: bool) -> RgbaImage {
    let mut skin = empty();
    for face in faces(slim).iter().filter(|face| !face.outer) {
        face.texels().for_each(|texel| set(&mut skin, texel, Rgba([214, 164, 128, 255])));
    }
    for (x, color) in [
        (9, [255, 255, 255, 255]),
        (10, [70, 90, 150, 255]),
        (13, [70, 90, 150, 255]),
        (14, [255, 255, 255, 255]),
    ] {
        set(&mut skin, texel(x, 12), Rgba(color));
    }
    skin
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pixel of the model has its own colour.
    fn colorful(slim: bool) -> RgbaImage {
        let mut image = empty();
        for texel in Layout::new(slim).used() {
            let (x, y) = position(texel);
            set(&mut image, texel, Rgba([x as u8 + 1, y as u8 + 1, 7, 255]));
        }
        image
    }

    #[test]
    fn slim_arms_become_classic_and_slim_again() {
        let slim = colorful(true);
        let classic = convert_arms(&slim, false);
        assert!(Layout::new(false).used().all(|texel| get(&classic, texel)[3] == 255));
        assert_eq!(convert_arms(&classic, true), slim);
        let slim = convert_arms(&colorful(false), true);
        // Nothing is left where slim arms have no pixels, which is how the game tells them apart.
        assert_eq!(*slim.get_pixel(54, 20), EMPTY);
        assert_eq!(slim.get_pixel(46, 20), colorful(false).get_pixel(47, 20));
    }

    #[test]
    fn old_skins_get_a_left_half() {
        let mut old = image::imageops::crop_imm(&colorful(false), 0, 0, 64, 32).to_image();
        let skin = read(&write(&old)).unwrap();
        // The outside of the right leg becomes the outside of the left one.
        assert_eq!(skin.get_pixel(23, 52), old.get_pixel(4, 20));
        assert_eq!(skin.get_pixel(40, 8)[3], 255);
        for pixel in old.pixels_mut() {
            pixel[3] = 255;
        }
        assert_eq!(*read(&write(&old)).unwrap().get_pixel(40, 8), EMPTY);
        assert!(read(&write(&RgbaImage::new(128, 128))).is_none());
        assert!(read(b"no picture").is_none());
    }

    #[test]
    fn a_hat_is_cut_out_of_a_skin() {
        let layout = Layout::new(false);
        let skin = colorful(false);
        let hat = cut_out(&skin, &layout, &[Piece::Hat], None);
        assert_eq!(hat.pixels().filter(|pixel| pixel[3] > 0).count(), 384);
        assert_eq!(hat.get_pixel(40, 8), skin.get_pixel(40, 8));
        assert_eq!(Piece::in_image(&hat, &layout), [Piece::Hat]);
        assert_eq!(Piece::in_image(&skin, &layout), Piece::ALL);
        let mut selected = vec![false; 4096];
        selected[texel(40, 8) as usize] = true;
        selected[texel(8, 8) as usize] = true;
        assert_eq!(
            cut_out(&skin, &layout, &[Piece::Hat], Some(&selected))
                .pixels()
                .filter(|pixel| pixel[3] > 0)
                .count(),
            1
        );
    }

    #[test]
    fn slim_parts_are_recognized() {
        for (slim, piece) in [
            (false, Piece::Sleeves),
            (true, Piece::Sleeves),
            (false, Piece::Arms),
            (true, Piece::Arms),
        ] {
            let part = cut_out(&colorful(slim), &Layout::new(slim), &[piece], None);
            assert_eq!(part_is_slim(&part), slim, "{piece:?}");
        }
        assert!(!part_is_slim(&cut_out(
            &colorful(true),
            &Layout::new(true),
            &[Piece::Hat, Piece::Body, Piece::Legs],
            None
        )));
    }
}
