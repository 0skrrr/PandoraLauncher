//! The player model as the skin editor shows it: where every pixel of the texture is on the model,
//! a picture of it without lighting tricks or animations, and which pixel is under the pointer.

use image::{Rgba, RgbaImage};

use super::{BodyPartDef, BodyPartType, MAX_HEIGHT_AT_ANY_ANGLE, Mat3, PLAYER_MODEL, SLIM_PLAYER_MODEL, V3};

/// Skins are 64 by 64 pixels.
pub const SIZE: u32 = 64;
pub const TEXELS: usize = (SIZE * SIZE) as usize;

/// A pixel of the texture, as `y * 64 + x`.
pub type Texel = u16;

pub fn texel(x: u32, y: u32) -> Texel {
    (y * SIZE + x) as Texel
}

pub fn position(texel: Texel) -> (u32, u32) {
    (texel as u32 % SIZE, texel as u32 / SIZE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Limb {
    Head,
    Body,
    RightArm,
    LeftArm,
    RightLeg,
    LeftLeg,
}

impl Limb {
    pub const ALL: [Self; 6] = [
        Self::Head,
        Self::Body,
        Self::RightArm,
        Self::LeftArm,
        Self::RightLeg,
        Self::LeftLeg,
    ];

    pub fn is_arm(self) -> bool {
        matches!(self, Self::RightArm | Self::LeftArm)
    }

    /// How far it moves away from the rest when the model is spread out.
    fn spread(self) -> V3 {
        match self {
            Self::Head => V3::new(0.0, 2.5, 0.0),
            Self::Body => V3::new(0.0, 0.0, 0.0),
            Self::RightArm => V3::new(-4.0, 0.0, 0.0),
            Self::LeftArm => V3::new(4.0, 0.0, 0.0),
            Self::RightLeg => V3::new(-2.0, -2.5, 0.0),
            Self::LeftLeg => V3::new(2.0, -2.5, 0.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Front,
    Back,
    /// The player's right.
    Right,
    Left,
    Top,
    Bottom,
}

/// In the order of [`BodyPartDef::to_quads`].
const SIDES: [Side; 6] = [
    Side::Front,
    Side::Back,
    Side::Right,
    Side::Left,
    Side::Top,
    Side::Bottom,
];

/// One side of a body part, or of the layer around it.
#[derive(Clone, Copy, Debug)]
pub struct Face {
    pub limb: Limb,
    pub outer: bool,
    pub side: Side,
    /// Where it is in the texture.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// The corner of the pixel at `x`, `y` on the model, and the way to the next pixel in each direction.
    origin: V3,
    right: V3,
    down: V3,
    normal: V3,
}

impl Face {
    fn new(part: &BodyPartDef, index: usize) -> Option<Self> {
        let (limb, outer) = match part.part_type {
            BodyPartType::Head => (Limb::Head, false),
            BodyPartType::Body => (Limb::Body, false),
            BodyPartType::RightArm => (Limb::RightArm, false),
            BodyPartType::LeftArm => (Limb::LeftArm, false),
            BodyPartType::RightLeg => (Limb::RightLeg, false),
            BodyPartType::LeftLeg => (Limb::LeftLeg, false),
            BodyPartType::HeadOverlay => (Limb::Head, true),
            BodyPartType::BodyOverlay => (Limb::Body, true),
            BodyPartType::RightArmOverlay => (Limb::RightArm, true),
            BodyPartType::LeftArmOverlay => (Limb::LeftArm, true),
            BodyPartType::RightLegOverlay => (Limb::RightLeg, true),
            BodyPartType::LeftLegOverlay => (Limb::LeftLeg, true),
            BodyPartType::Cape => return None,
        };
        let quad = &part.to_quads()[index];
        let ([(u0, v0), (u1, _), _, (_, v3)], [a, b, _, d]) = (quad.uvs, quad.verts);
        // The first edge only goes along the texture's width, the last one along its height.
        let right = scale(sub(b, a), 1.0 / (u1 - u0));
        let down = scale(sub(d, a), 1.0 / (v3 - v0));
        let (x, y) = (u0.min(u1), v0.min(v3));
        Some(Self {
            limb,
            outer,
            side: SIDES[index],
            x: x as u32,
            y: y as u32,
            width: (u1 - u0).abs() as u32,
            height: (v3 - v0).abs() as u32,
            origin: add(a, add(scale(right, x - u0), scale(down, y - v0))),
            right,
            down,
            normal: quad.normal,
        })
    }

    pub fn texels(&self) -> impl Iterator<Item = Texel> + use<> {
        let (x, y, width, height) = (self.x, self.y, self.width, self.height);
        (y..y + height).flat_map(move |y| (x..x + width).map(move |x| texel(x, y)))
    }

    pub fn contains(&self, texel: Texel) -> bool {
        let (x, y) = position(texel);
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    /// A place on the model, by its place in the texture.
    fn at(&self, u: f64, v: f64) -> V3 {
        add(
            self.origin,
            add(scale(self.right, u - self.x as f64), scale(self.down, v - self.y as f64)),
        )
    }
}

/// Every side of the model.
pub fn faces(slim: bool) -> Vec<Face> {
    let parts = if slim { SLIM_PLAYER_MODEL } else { PLAYER_MODEL };
    parts.iter().flat_map(|part| (0..6).filter_map(|index| Face::new(part, index))).collect()
}

const NONE: Texel = Texel::MAX;

/// How the pixels of the texture belong together on the model.
pub struct Layout {
    pub faces: Vec<Face>,
    /// The face of every pixel, or `u8::MAX` for the unused ones.
    face_of: Vec<u8>,
    mirrored: Vec<Texel>,
    neighbours: Vec<[Texel; 4]>,
}

impl Layout {
    pub fn new(slim: bool) -> Self {
        type Key = (bool, i32, i32, i32);
        let key = |face: &Face, place: V3| -> Key {
            // No place is exactly between two of these steps, where it could be rounded either way.
            let round = |value: f64| (value * 52.359).round() as i32;
            (face.outer, round(place.x), round(place.y), round(place.z))
        };
        let faces = faces(slim);
        let mut face_of = vec![u8::MAX; TEXELS];
        let mut middles = rustc_hash::FxHashMap::default();
        // The pixels at both sides of the middle of every edge between two pixels, also around corners.
        let mut edges = rustc_hash::FxHashMap::<(Limb, Key), Vec<Texel>>::default();
        for (index, face) in faces.iter().enumerate() {
            for texel in face.texels() {
                let (u, v) = position(texel);
                let (u, v) = (u as f64, v as f64);
                face_of[texel as usize] = index as u8;
                middles.insert((key(face, face.at(u + 0.5, v + 0.5)), face.normal_key()), texel);
                for (du, dv) in [(0.5, 0.0), (0.0, 0.5), (1.0, 0.5), (0.5, 1.0)] {
                    edges.entry((face.limb, key(face, face.at(u + du, v + dv)))).or_default().push(texel);
                }
            }
        }

        let mut mirrored = vec![NONE; TEXELS];
        for ((middle, normal), texel) in &middles {
            let other = ((middle.0, -middle.1, middle.2, middle.3), (-normal.0, normal.1, normal.2));
            mirrored[*texel as usize] = middles.get(&other).copied().unwrap_or(NONE);
        }
        let mut neighbours = vec![[NONE; 4]; TEXELS];
        for pair in edges.values().filter(|pair| pair.len() == 2) {
            for (from, to) in [(pair[0], pair[1]), (pair[1], pair[0])] {
                if let Some(free) = neighbours[from as usize].iter_mut().find(|neighbour| **neighbour == NONE) {
                    *free = to;
                }
            }
        }
        Self {
            faces,
            face_of,
            mirrored,
            neighbours,
        }
    }

    /// The side a pixel is on. Parts of the texture aren't on the model.
    pub fn face(&self, texel: Texel) -> Option<&Face> {
        self.faces.get(*self.face_of.get(texel as usize)? as usize)
    }

    /// The same place on the other half of the player.
    pub fn mirrored(&self, texel: Texel) -> Option<Texel> {
        self.mirrored.get(texel as usize).copied().filter(|other| *other != NONE)
    }

    /// The pixels next to it, also around the corners of the body part.
    pub fn neighbours(&self, texel: Texel) -> impl Iterator<Item = Texel> + '_ {
        self.neighbours[texel as usize].iter().copied().filter(|other| *other != NONE)
    }

    pub fn used(&self) -> impl Iterator<Item = Texel> + '_ {
        (0..TEXELS as Texel).filter(|texel| self.face_of[*texel as usize] != u8::MAX)
    }
}

impl Face {
    fn normal_key(&self) -> (i8, i8, i8) {
        (self.normal.x as i8, self.normal.y as i8, self.normal.z as i8)
    }
}

/// Which of the two surfaces of the model are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Body,
    /// The body with the outer layer, of which empty pixels can be painted.
    Outer,
    /// The player as in the game.
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    /// How far the model is moved, in heights of the picture.
    pub pan: (f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub camera: Camera,
    pub surface: Surface,
    /// The texture itself instead of the model.
    pub flat: bool,
    pub spread: bool,
    pub grid: bool,
    /// A bit for each of [`Limb::ALL`].
    pub hidden: u8,
}

/// A face on the screen: the pixel `u`, `v` is at `origin + u * right + v * down`, counted from the face's corner.
struct Projected<'a> {
    face: &'a Face,
    origin: V3,
    right: V3,
    down: V3,
    determinant: f64,
    to_viewer: bool,
    shade: u16,
    depth: f64,
}

impl Projected<'_> {
    /// Which place of the face is at this place on the screen, if any.
    fn at(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let (x, y) = (x - self.origin.x, y - self.origin.y);
        let u = (x * self.down.y - y * self.down.x) / self.determinant;
        let v = (y * self.right.x - x * self.right.y) / self.determinant;
        (u >= 0.0 && v >= 0.0 && u < self.face.width as f64 && v < self.face.height as f64).then_some((u, v))
    }

    fn depth_at(&self, u: f64, v: f64) -> f64 {
        self.origin.z + u * self.right.z + v * self.down.z
    }

    fn texel(&self, u: f64, v: f64) -> Texel {
        texel(self.face.x + u as u32, self.face.y + v as u32)
    }
}

const SAME_DEPTH: f64 = 1e-6;

/// The model in a picture of a certain size, seen by a [`View`].
pub struct Scene<'a> {
    view: View,
    layout: &'a Layout,
    projected: Vec<Projected<'a>>,
    width: u32,
    height: u32,
}

impl<'a> Scene<'a> {
    pub fn new(layout: &'a Layout, view: View, width: u32, height: u32) -> Self {
        let mut scene = Self {
            view,
            layout,
            projected: Vec::new(),
            width,
            height,
        };
        if !view.flat {
            scene.project();
        }
        scene
    }

    fn middle(&self) -> (f64, f64) {
        let height = self.height as f64;
        (
            self.width as f64 / 2.0 + self.view.camera.pan.0 * height,
            height / 2.0 + self.view.camera.pan.1 * height,
        )
    }

    fn project(&mut self) {
        let camera = self.view.camera;
        let rotation = Mat3::rotation_yx(camera.yaw.to_radians(), camera.pitch.to_radians());
        // A bit of room around the model.
        let room = if self.view.spread { 9.0 } else { 2.0 };
        let scale_by = self.height as f64 / (MAX_HEIGHT_AT_ANY_ANGLE + room) * camera.zoom;
        let (middle_x, middle_y) = self.middle();
        let project = |v: V3| {
            let v = rotation.transform(v);
            V3::new(v.x * scale_by, -v.y * scale_by, v.z)
        };
        let light0 = V3::new(0.16169041669088866, 0.8084520834544432, -0.5659164584181102);
        let light1 = V3::new(-0.16169041669088866, 0.8084520834544432, 0.5659164584181102);

        for face in &self.layout.faces {
            let hidden = self.view.hidden & (1 << face.limb as u8) != 0;
            if hidden || (face.outer && self.view.surface == Surface::Body) {
                continue;
            }
            let mut normal = rotation.transform(face.normal);
            let to_viewer = normal.z > 0.0;
            if !to_viewer {
                // Through the holes in the outer layer its other side can be seen.
                if !face.outer || self.view.surface != Surface::Both {
                    continue;
                }
                normal = scale(normal, -1.0);
            }
            let moved = if self.view.spread {
                add(face.origin, face.limb.spread())
            } else {
                face.origin
            };
            let (origin, right, down) = (project(moved), project(face.right), project(face.down));
            let determinant = right.x * down.y - right.y * down.x;
            if determinant.abs() < 1e-6 {
                continue;
            }
            let light = (normal.dot(light0).clamp(0.0, 1.0) + normal.dot(light1).clamp(0.0, 1.0)).min(1.0);
            let origin = V3::new(origin.x + middle_x, origin.y + middle_y, origin.z);
            self.projected.push(Projected {
                face,
                origin,
                right,
                down,
                determinant,
                to_viewer,
                // Less shadow than in the game, so colours look like the chosen ones.
                shade: ((light * 0.25 + 0.75) * 255.0) as u16,
                depth: origin.z + right.z * face.width as f64 / 2.0 + down.z * face.height as f64 / 2.0,
            });
        }
        self.projected.sort_by(|a, b| a.depth.total_cmp(&b.depth));
    }

    /// The flat texture's left top corner and the size of a pixel.
    fn flat(&self) -> (f64, f64, f64) {
        let (x, y) = self.middle();
        let size = (self.height.min(self.width) as f64 / (SIZE as f64 + 2.0) * self.view.camera.zoom).max(1.0);
        (x - size * SIZE as f64 / 2.0, y - size * SIZE as f64 / 2.0, size)
    }

    /// Whether a pixel of the flat texture is shown.
    fn is_shown(&self, texel: Texel) -> bool {
        self.layout.face(texel).is_some_and(|face| {
            self.view.hidden & (1 << face.limb as u8) == 0 && (!face.outer || self.view.surface != Surface::Body)
        })
    }

    /// The pixel under the pointer that can be painted: of the outer layer also where it's empty.
    pub fn paintable_at(&self, x: f64, y: f64) -> Option<Texel> {
        self.find(x, y, |face, _| face.outer == (self.view.surface == Surface::Outer))
    }

    /// The pixel under the pointer that has a colour.
    pub fn visible_at(&self, x: f64, y: f64, texture: &RgbaImage) -> Option<Texel> {
        self.find(x, y, |_, texel| {
            let (x, y) = position(texel);
            texture.get_pixel(x, y)[3] > 0
        })
    }

    fn find(&self, x: f64, y: f64, accept: impl Fn(&Face, Texel) -> bool) -> Option<Texel> {
        if self.view.flat {
            let (left, top, size) = self.flat();
            let (u, v) = ((x - left) / size, (y - top) / size);
            let inside = |value: f64| (0.0..SIZE as f64).contains(&value);
            return (inside(u) && inside(v))
                .then(|| texel(u as u32, v as u32))
                .filter(|texel| self.is_shown(*texel));
        }
        self.projected
            .iter()
            .filter(|face| face.to_viewer)
            .filter_map(|face| {
                let (u, v) = face.at(x, y)?;
                let texel = face.texel(u, v);
                accept(face.face, texel).then(|| (face.depth_at(u, v), texel))
            })
            // Where an arm and a leg are equally close, the one that's drawn first stays on top.
            .reduce(|best, next| if next.0 > best.0 + SAME_DEPTH { next } else { best })
            .map(|(_, texel)| texel)
    }

    /// The corners of a pixel on the screen, if it's on a side that can be seen.
    pub fn outline(&self, texel: Texel) -> Option<[(f64, f64); 4]> {
        let (x, y) = position(texel);
        const CORNERS: [(f64, f64); 4] = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        if self.view.flat {
            let (left, top, size) = self.flat();
            return Some(CORNERS.map(|(u, v)| (left + (x as f64 + u) * size, top + (y as f64 + v) * size)));
        }
        let face = self.projected.iter().find(|face| face.to_viewer && face.face.contains(texel))?;
        Some(CORNERS.map(|(u, v)| {
            let (u, v) = ((x - face.face.x) as f64 + u, (y - face.face.y) as f64 + v);
            (
                face.origin.x + u * face.right.x + v * face.down.x,
                face.origin.y + u * face.right.y + v * face.down.y,
            )
        }))
    }

    /// Draws it. `selected` are the pixels to mark, `line` is the width of the grid's lines.
    pub fn draw(&self, texture: &RgbaImage, selected: Option<&[bool]>, line: f64) -> RgbaImage {
        let mut output = RgbaImage::new(self.width, self.height);
        if self.view.flat {
            self.draw_flat(texture, selected, line, &mut output);
            return output;
        }
        let mut depths = vec![f64::MIN; (self.width * self.height) as usize];
        for projected in &self.projected {
            self.draw_face(projected, texture, selected, line, &mut output, &mut depths);
        }
        output
    }

    fn draw_face(
        &self,
        face: &Projected,
        texture: &RgbaImage,
        selected: Option<&[bool]>,
        line: f64,
        output: &mut RgbaImage,
        depths: &mut [f64],
    ) {
        let (width, height) = (face.face.width as f64, face.face.height as f64);
        let corners = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)].map(|(u, v)| {
            (
                face.origin.x + u * face.right.x + v * face.down.x,
                face.origin.y + u * face.right.y + v * face.down.y,
            )
        });
        let range = |values: [f64; 4], end: u32| {
            let min = values.into_iter().fold(f64::MAX, f64::min).floor().max(0.0) as u32;
            let max = values.into_iter().fold(f64::MIN, f64::max).ceil().clamp(0.0, end as f64) as u32;
            min..max
        };
        // How wide a pixel of the texture is on the screen.
        let across = face.determinant.abs() / face.down.x.hypot(face.down.y);
        let along = face.determinant.abs() / face.right.x.hypot(face.right.y);
        let grid = self.view.grid && face.to_viewer && across.min(along) > line * 4.0;
        // Nothing to paint there, but it shows that the outer layer can be painted.
        let show_empty = self.view.surface == Surface::Outer && face.face.outer;

        for y in range(corners.map(|corner| corner.1), self.height) {
            for x in range(corners.map(|corner| corner.0), self.width) {
                let Some((u, v)) = face.at(x as f64 + 0.5, y as f64 + 0.5) else {
                    continue;
                };
                let depth = face.depth_at(u, v);
                let index = (y * self.width + x) as usize;
                if depth <= depths[index] + SAME_DEPTH {
                    continue;
                }
                let texel = face.texel(u, v);
                let mut color = texture.get_pixel(texel as u32 % SIZE, texel as u32 / SIZE).0;
                let on_line = grid && (u.fract() * across < line || v.fract() * along < line);
                let selected = selected.is_some_and(|selected| selected[texel as usize]);
                if color[3] == 0 {
                    let sign = if !face.face.outer {
                        // The game shows it black, the pattern says that something is missing.
                        let odd = (u * 2.0) as u32 + (v * 2.0) as u32;
                        Some([if odd.is_multiple_of(2) { 70 } else { 40 }, 40, 48, 255])
                    } else if selected {
                        Some([SELECTED[0], SELECTED[1], SELECTED[2], 110])
                    } else {
                        (show_empty && on_line).then_some([128, 128, 128, 120])
                    };
                    let Some(sign) = sign else { continue };
                    blend(output.get_pixel_mut(x, y), sign);
                    if !face.face.outer {
                        depths[index] = depth;
                    }
                    continue;
                }
                if !face.face.outer {
                    color[3] = 255;
                }
                for channel in &mut color[..3] {
                    *channel = (*channel as u16 * face.shade / 255) as u8;
                }
                mark(&mut color, selected, on_line);
                blend(output.get_pixel_mut(x, y), color);
                depths[index] = depth;
            }
        }
    }

    fn draw_flat(&self, texture: &RgbaImage, selected: Option<&[bool]>, line: f64, output: &mut RgbaImage) {
        let (left, top, size) = self.flat();
        let grid = self.view.grid && size > line * 4.0;
        for (x, y, pixel) in output.enumerate_pixels_mut() {
            let (u, v) = ((x as f64 + 0.5 - left) / size, (y as f64 + 0.5 - top) / size);
            if u < 0.0 || v < 0.0 || u >= SIZE as f64 || v >= SIZE as f64 {
                continue;
            }
            let texel = texel(u as u32, v as u32);
            if !self.is_shown(texel) {
                continue;
            }
            let shade = if ((u * 2.0) as u32 + (v * 2.0) as u32).is_multiple_of(2) {
                72
            } else {
                56
            };
            let mut color = [shade, shade, shade, 255];
            let on_top = texture.get_pixel(u as u32, v as u32).0;
            let mut below = Rgba(color);
            blend(&mut below, on_top);
            color = below.0;
            let on_line = grid && (u.fract() * size < line || v.fract() * size < line);
            mark(&mut color, selected.is_some_and(|selected| selected[texel as usize]), on_line);
            *pixel = Rgba(color);
        }
        self.draw_borders(line, output);
    }

    /// Lines around the sides, to tell them apart in the flat view.
    fn draw_borders(&self, line: f64, output: &mut RgbaImage) {
        let (left, top, size) = self.flat();
        for face in self.layout.faces.iter().filter(|face| self.is_shown(texel(face.x, face.y))) {
            let (x0, y0) = (left + face.x as f64 * size, top + face.y as f64 * size);
            let (x1, y1) = (x0 + face.width as f64 * size, y0 + face.height as f64 * size);
            for (x0, y0, x1, y1) in [
                (x0, y0, x1, y0 + line),
                (x0, y1 - line, x1, y1),
                (x0, y0, x0 + line, y1),
                (x1 - line, y0, x1, y1),
            ] {
                let clamp = |value: f64, end: u32| value.round().clamp(0.0, end as f64) as u32;
                for y in clamp(y0, self.height)..clamp(y1, self.height) {
                    for x in clamp(x0, self.width)..clamp(x1, self.width) {
                        blend(output.get_pixel_mut(x, y), [150, 150, 150, 200]);
                    }
                }
            }
        }
    }
}

const SELECTED: [u8; 3] = [64, 156, 255];

/// Shows that a pixel is selected, and the line around it.
fn mark(color: &mut [u8; 4], selected: bool, on_line: bool) {
    if selected {
        let mut pixel = Rgba(*color);
        blend(&mut pixel, [SELECTED[0], SELECTED[1], SELECTED[2], 110]);
        *color = pixel.0;
    }
    if on_line {
        let light = color[0] as u32 * 3 + color[1] as u32 * 6 + color[2] as u32 > 1280;
        for channel in &mut color[..3] {
            let to = if light { 0 } else { 255 };
            *channel = ((*channel as i32 * 5 + to) / 6) as u8;
        }
    }
}

/// Puts a colour on top of another one.
pub fn blend(below: &mut Rgba<u8>, top: [u8; 4]) {
    let (top_alpha, below_alpha) = (top[3] as u32, below[3] as u32);
    if top_alpha == 255 || below_alpha == 0 {
        *below = Rgba(top);
        return;
    }
    if top_alpha == 0 {
        return;
    }
    // Both alphas times 255.
    let rest = below_alpha * (255 - top_alpha);
    let alpha = top_alpha * 255 + rest;
    for channel in 0..3 {
        let sum = top[channel] as u32 * top_alpha * 255 + below[channel] as u32 * rest;
        below[channel] = ((sum + alpha / 2) / alpha) as u8;
    }
    below[3] = ((alpha + 127) / 255) as u8;
}

fn add(a: V3, b: V3) -> V3 {
    V3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn sub(a: V3, b: V3) -> V3 {
    V3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

fn scale(v: V3, by: f64) -> V3 {
    V3::new(v.x * by, v.y * by, v.z * by)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(yaw: f64, surface: Surface) -> View {
        let camera = Camera {
            yaw,
            pitch: 0.0,
            zoom: 1.0,
            pan: (0.0, 0.0),
        };
        View {
            camera,
            surface,
            flat: false,
            spread: false,
            grid: false,
            hidden: 0,
        }
    }

    #[test]
    fn every_face_is_where_the_game_has_it() {
        let layout = Layout::new(false);
        let face = |x, y| layout.face(texel(x, y)).map(|face| (face.limb, face.outer, face.side));
        assert_eq!(face(8, 8), Some((Limb::Head, false, Side::Front)));
        assert_eq!(face(40, 0), Some((Limb::Head, true, Side::Top)));
        assert_eq!(face(44, 20), Some((Limb::RightArm, false, Side::Front)));
        assert_eq!(face(55, 31), Some((Limb::RightArm, false, Side::Back)));
        assert_eq!(face(63, 63), Some((Limb::LeftArm, true, Side::Back)));
        assert_eq!(face(0, 0), None);
        assert_eq!(layout.used().count(), 2 * (384 + 352 + 4 * 224));
        assert_eq!(
            Layout::new(true).used().count(),
            2 * (384 + 352 + 2 * 224 + 2 * (2 * 48 + 2 * 36 + 2 * 12))
        );
        assert!(Layout::new(true).face(texel(54, 20)).is_none());
    }

    #[test]
    fn mirroring_goes_to_the_other_half() {
        for slim in [false, true] {
            let layout = Layout::new(slim);
            assert_eq!(layout.mirrored(texel(8, 8)), Some(texel(15, 8)));
            // From the outside of the right arm to that of the left one.
            let width = if slim { 3 } else { 4 };
            assert_eq!(layout.mirrored(texel(40, 20)), Some(texel(32 + 4 + width + 3, 52)));
            assert_eq!(layout.mirrored(texel(4, 20)), Some(texel(23, 52)));
            for texel in layout.used() {
                assert_eq!(layout.mirrored(layout.mirrored(texel).unwrap()), Some(texel));
            }
        }
    }

    #[test]
    fn pixels_have_neighbours_around_corners() {
        let layout = Layout::new(true);
        for texel in layout.used() {
            assert_eq!(layout.neighbours(texel).count(), 4);
        }
        let next: Vec<_> = layout.neighbours(texel(8, 8)).collect();
        for expected in [texel(9, 8), texel(8, 9), texel(7, 8), texel(8, 7)] {
            assert!(next.contains(&expected));
        }
    }

    #[test]
    fn the_pointer_finds_the_pixel_that_is_drawn_there() {
        let layout = Layout::new(false);
        // Every pixel gets its own colour.
        let texture = RgbaImage::from_fn(SIZE, SIZE, |x, y| Rgba([(x * 4) as u8, (y * 4) as u8, 0, 255]));
        for (yaw, surface) in [
            (0.0, Surface::Body),
            (30.0, Surface::Outer),
            (200.0, Surface::Body),
            (95.0, Surface::Outer),
        ] {
            let view = View {
                camera: Camera {
                    pitch: 15.0,
                    ..view(yaw, surface).camera
                },
                ..view(yaw, surface)
            };
            let mut scene = Scene::new(&layout, view, 300, 400);
            scene.projected.iter_mut().for_each(|face| face.shade = 255);
            let picture = scene.draw(&texture, None, 1.0);
            let mut found = 0;
            for (x, y, pixel) in picture.enumerate_pixels() {
                let shown = (pixel[3] > 0).then(|| texel(pixel[0] as u32 / 4, pixel[1] as u32 / 4));
                assert_eq!(scene.visible_at(x as f64 + 0.5, y as f64 + 0.5, &texture), shown);
                found += shown.is_some() as usize;
            }
            assert!(found > 10_000, "{found}");
        }
    }

    #[test]
    fn empty_outer_pixels_can_be_painted() {
        let layout = Layout::new(false);
        let scene = Scene::new(&layout, view(0.0, Surface::Outer), 400, 400);
        let texel = scene.paintable_at(200.0, 60.0).unwrap();
        let face = layout.face(texel).unwrap();
        assert_eq!((face.limb, face.outer, face.side), (Limb::Head, true, Side::Front));
        let [(left, top), _, (right, bottom), _] = scene.outline(texel).unwrap();
        assert!(left <= 200.0 && right >= 200.0 && top <= 60.0 && bottom >= 60.0);
        assert_eq!(scene.visible_at(200.0, 60.0, &RgbaImage::new(SIZE, SIZE)), None);
        let body = Scene::new(&layout, view(0.0, Surface::Body), 400, 400).paintable_at(200.0, 60.0).unwrap();
        assert!(!layout.face(body).unwrap().outer);
        let hidden = View {
            hidden: 1,
            ..view(0.0, Surface::Outer)
        };
        assert_eq!(Scene::new(&layout, hidden, 400, 400).paintable_at(200.0, 60.0), None);
    }
}
