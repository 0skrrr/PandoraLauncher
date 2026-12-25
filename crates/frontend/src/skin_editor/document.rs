//! The skin that's being edited: its layers, what the tools do to them, and undo.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use image::{Rgba, RgbaImage};
use rand::Rng;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

use crate::skin_renderer::edit::{Layout, Limb, Side, TEXELS, Texel, blend, position, texel};

use super::{
    color::{Adjustment, Color, shade},
    texture::{self, EMPTY, get, set},
};

/// Every step only keeps the layers that changed.
const MAX_UNDO: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Pencil,
    Eraser,
    /// Paints random lighter and darker shades of the colour.
    AutoTone,
    Fill,
    Darken,
    Lighten,
    Picker,
    Select,
}

impl Tool {
    pub const ALL: [Self; 8] = [
        Self::Pencil,
        Self::Eraser,
        Self::AutoTone,
        Self::Fill,
        Self::Darken,
        Self::Lighten,
        Self::Picker,
        Self::Select,
    ];

    /// Whether it follows the pointer with a brush.
    pub fn has_brush(self) -> bool {
        matches!(self, Self::Pencil | Self::Eraser | Self::AutoTone | Self::Darken | Self::Lighten)
    }
}

/// Which pixels a click fills or selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The brush. Only for selecting.
    Brush,
    /// The pixels of the same colour next to each other, also around corners.
    Area,
    Side,
    /// All sides of the body part.
    Limb,
    /// Everything with the same colour.
    Color,
}

/// How the tools are set up.
#[derive(Clone, Copy, Debug)]
pub struct Brush {
    pub color: Color,
    pub size: u32,
    pub mirror: bool,
    /// For auto tone, 1 to 10.
    pub strength: f32,
    /// For darken and lighten.
    pub shift_hue: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub name: Arc<str>,
    pub image: Arc<RgbaImage>,
    pub visible: bool,
    /// Whether it takes off what the layers below have on the outer layer of the same body parts,
    /// such as the hair under a hat.
    pub clears_below: bool,
}

impl Layer {
    pub fn new(name: Arc<str>, image: RgbaImage) -> Self {
        Self {
            name,
            image: Arc::new(image),
            visible: true,
            clears_below: false,
        }
    }
}

pub type Selection = Arc<[bool]>;

/// What undo brings back.
#[derive(Clone, PartialEq)]
struct State {
    slim: bool,
    /// The lowest one first.
    layers: Vec<Layer>,
    active: usize,
    selection: Option<Selection>,
}

pub struct Document {
    state: State,
    undo: Vec<State>,
    redo: Vec<State>,
    /// The pixels the current stroke changed, so shading doesn't add up in one stroke.
    stroke: Option<FxHashSet<Texel>>,
    /// Shown on the active layer, but not part of it yet.
    adjustment: Adjustment,
    layout: Arc<Layout>,
    /// Different after every change, also from that of other documents.
    revision: u64,
}

fn new_revision() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed)
}

impl Document {
    pub fn new(name: Arc<str>, image: RgbaImage, slim: bool) -> Self {
        Self::with_layers(vec![Layer::new(name, image)], 0, slim)
    }

    fn with_layers(layers: Vec<Layer>, active: usize, slim: bool) -> Self {
        Self {
            state: State {
                slim,
                layers,
                active,
                selection: None,
            },
            undo: Vec::new(),
            redo: Vec::new(),
            stroke: None,
            adjustment: Adjustment::default(),
            layout: Arc::new(Layout::new(slim)),
            revision: new_revision(),
        }
    }

    pub fn layout(&self) -> &Arc<Layout> {
        &self.layout
    }

    pub fn layers(&self) -> &[Layer] {
        &self.state.layers
    }

    pub fn active(&self) -> usize {
        self.state.active
    }

    pub fn active_layer(&self) -> &Layer {
        &self.state.layers[self.state.active]
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.state.selection.as_ref()
    }

    pub fn slim(&self) -> bool {
        self.state.slim
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Does one step that can be undone. Nothing is remembered if it changes nothing.
    fn step(&mut self, change: impl FnOnce(&mut Self)) {
        self.apply_adjustment();
        self.end_stroke();
        let before = self.state.clone();
        change(self);
        self.remember(before);
    }

    fn remember(&mut self, before: State) {
        if before == self.state {
            return;
        }
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
        self.revision = new_revision();
    }

    pub fn undo(&mut self) {
        self.end_stroke();
        if self.adjustment != Adjustment::default() {
            self.set_adjustment(Adjustment::default());
        } else if let Some(state) = self.undo.pop() {
            let state = std::mem::replace(&mut self.state, state);
            self.redo.push(state);
            self.state_replaced();
        }
    }

    pub fn redo(&mut self) {
        self.end_stroke();
        self.adjustment = Adjustment::default();
        if let Some(state) = self.redo.pop() {
            let state = std::mem::replace(&mut self.state, state);
            self.undo.push(state);
            self.state_replaced();
        }
    }

    fn state_replaced(&mut self) {
        self.layout = Arc::new(Layout::new(self.state.slim));
        self.revision = new_revision();
    }

    fn image_mut(&mut self) -> &mut RgbaImage {
        Arc::make_mut(&mut self.state.layers[self.state.active].image)
    }

    // Painting

    /// Everything until [`Self::end_stroke`] is one step.
    pub fn start_stroke(&mut self) {
        self.apply_adjustment();
        self.end_stroke();
        self.stroke = Some(FxHashSet::default());
        self.undo.push(self.state.clone());
    }

    pub fn end_stroke(&mut self) {
        if self.stroke.take().is_none() {
            return;
        }
        if let Some(before) = self.undo.pop() {
            self.remember(before);
        }
    }

    /// The pixels a brush covers, on the side its middle is on.
    pub fn brush_texels(&self, middle: Texel, brush: &Brush) -> Vec<Texel> {
        let Some(face) = self.layout.face(middle) else {
            return Vec::new();
        };
        let (x, y) = position(middle);
        let before = (brush.size - 1) / 2;
        let left = x.saturating_sub(before).max(face.x);
        let top = y.saturating_sub(before).max(face.y);
        let right = (x + brush.size - before).min(face.x + face.width);
        let bottom = (y + brush.size - before).min(face.y + face.height);
        let texels = (top..bottom).flat_map(|y| (left..right).map(move |x| texel(x, y))).collect();
        self.with_mirrored(texels, brush.mirror)
    }

    fn with_mirrored(&self, mut texels: Vec<Texel>, mirror: bool) -> Vec<Texel> {
        if mirror {
            for index in 0..texels.len() {
                if let Some(other) = self.layout.mirrored(texels[index])
                    && !texels.contains(&other)
                {
                    texels.push(other);
                }
            }
        }
        texels
    }

    /// Paints with the brush, during a stroke.
    pub fn paint(&mut self, tool: Tool, middle: Texel, brush: &Brush) {
        let texels = self.brush_texels(middle, brush);
        let selection = self.state.selection.clone();
        let Some(mut stroke) = self.stroke.take() else { return };
        let image = self.image_mut();
        let mut changed = false;
        for texel in texels {
            if selection.as_ref().is_some_and(|selection| !selection[texel as usize]) || !stroke.insert(texel) {
                continue;
            }
            let old = get(image, texel);
            let new = match tool {
                Tool::Pencil => Rgba(brush.color),
                Tool::Eraser => EMPTY,
                Tool::AutoTone => {
                    let steps = rand::thread_rng().gen_range(-1.0..=1.0) * brush.strength * 0.4;
                    Rgba(shade(brush.color, steps, brush.shift_hue))
                },
                Tool::Darken | Tool::Lighten if old[3] > 0 => {
                    Rgba(shade(old.0, if tool == Tool::Darken { -1.0 } else { 1.0 }, brush.shift_hue))
                },
                _ => continue,
            };
            changed |= new != old;
            set(image, texel, new);
        }
        self.stroke = Some(stroke);
        if changed {
            self.revision = new_revision();
        }
    }

    /// The pixels around `start` that belong together.
    pub fn scope_texels(&self, scope: Scope, start: Texel, brush: &Brush) -> Vec<Texel> {
        let Some(face) = self.layout.face(start) else {
            return Vec::new();
        };
        let image = &self.active_layer().image;
        let same = |a: Rgba<u8>, b: Rgba<u8>| a == b || (a[3] == 0 && b[3] == 0);
        let color = get(image, start);
        let texels = match scope {
            Scope::Brush => return self.brush_texels(start, brush),
            Scope::Area => {
                let mut found = FxHashSet::from_iter([start]);
                let mut next = vec![start];
                while let Some(texel) = next.pop() {
                    for neighbour in self.layout.neighbours(texel) {
                        if same(get(image, neighbour), color) && found.insert(neighbour) {
                            next.push(neighbour);
                        }
                    }
                }
                found.into_iter().collect()
            },
            Scope::Side => face.texels().collect(),
            Scope::Limb => self
                .layout
                .faces
                .iter()
                .filter(|other| (other.limb, other.outer) == (face.limb, face.outer))
                .flat_map(|face| face.texels())
                .collect(),
            Scope::Color => self.layout.used().filter(|texel| same(get(image, *texel), color)).collect(),
        };
        self.with_mirrored(texels, brush.mirror)
    }

    pub fn fill(&mut self, scope: Scope, start: Texel, brush: &Brush) {
        self.step(|document| {
            let texels = document.scope_texels(scope, start, brush);
            let selection = document.state.selection.clone();
            let image = document.image_mut();
            for texel in texels
                .into_iter()
                .filter(|texel| selection.as_ref().is_none_or(|selection| selection[*texel as usize]))
            {
                set(image, texel, Rgba(brush.color));
            }
        });
    }

    // Selecting

    /// Adds pixels to the selection, or takes them out of it.
    pub fn select(&mut self, scope: Scope, start: Texel, brush: &Brush, add: bool) {
        let texels = self.scope_texels(scope, start, brush);
        // Dragging with the brush is one step.
        if self.stroke.is_some() {
            self.change_selection(&texels, add);
            self.revision = new_revision();
        } else {
            self.step(|document| document.change_selection(&texels, add));
        }
    }

    fn change_selection(&mut self, texels: &[Texel], add: bool) {
        let mut selection = self
            .state
            .selection
            .as_ref()
            .map_or_else(|| vec![false; TEXELS], |selection| selection.to_vec());
        texels.iter().for_each(|texel| selection[*texel as usize] = add);
        self.state.selection = selection.contains(&true).then(|| selection.into());
    }

    pub fn select_all(&mut self) {
        self.step(|document| {
            let image = document.active_layer().image.clone();
            let used: Vec<_> = document.layout.used().filter(|texel| get(&image, *texel)[3] > 0).collect();
            document.state.selection = None;
            document.change_selection(&used, true);
        });
    }

    pub fn clear_selection(&mut self) {
        self.step(|document| document.state.selection = None);
    }

    /// Empties the selected pixels of the active layer.
    pub fn erase_selected(&mut self) {
        self.step(|document| {
            let Some(selection) = document.state.selection.clone() else {
                return;
            };
            let image = document.image_mut();
            for texel in (0..TEXELS as Texel).filter(|texel| selection[*texel as usize]) {
                set(image, texel, EMPTY);
            }
        });
    }

    /// Moves the selected pixels to a layer of their own.
    pub fn selection_to_layer(&mut self, name: Arc<str>) {
        self.step(|document| {
            let Some(selection) = document.state.selection.take() else {
                return;
            };
            let mut moved = texture::empty();
            let image = document.image_mut();
            for texel in (0..TEXELS as Texel).filter(|texel| selection[*texel as usize]) {
                set(&mut moved, texel, get(image, texel));
                set(image, texel, EMPTY);
            }
            document.insert_layer(Layer::new(name, moved));
        });
    }

    // Layers

    fn insert_layer(&mut self, layer: Layer) {
        self.state.active += 1;
        self.state.layers.insert(self.state.active, layer);
    }

    /// Puts a layer above the active one.
    pub fn add_layer(&mut self, name: Arc<str>) {
        self.step(|document| document.insert_layer(Layer::new(name, texture::empty())));
    }

    /// Puts a skin part on top of everything. Its arms have to fit those of `slim`.
    pub fn add_part(&mut self, name: Arc<str>, image: &RgbaImage, slim: bool, clears_below: bool) {
        let image = if slim == self.state.slim {
            image.clone()
        } else {
            texture::convert_arms(image, self.state.slim)
        };
        self.step(|document| {
            document.state.active = document.state.layers.len() - 1;
            document.insert_layer(Layer {
                clears_below,
                ..Layer::new(name, image)
            });
            document.state.selection = None;
        });
    }

    pub fn choose_layer(&mut self, index: usize) {
        self.apply_adjustment();
        self.end_stroke();
        // Not worth a step.
        self.state.active = index.min(self.state.layers.len() - 1);
        self.revision = new_revision();
    }

    pub fn toggle_visible(&mut self, index: usize) {
        self.step(|document| document.state.layers[index].visible ^= true);
    }

    pub fn toggle_clears_below(&mut self) {
        self.step(|document| document.state.layers[document.state.active].clears_below ^= true);
    }

    pub fn delete_layer(&mut self) {
        if self.state.layers.len() < 2 {
            return;
        }
        self.step(|document| {
            document.state.layers.remove(document.state.active);
            document.state.active = document.state.active.saturating_sub(1);
        });
    }

    /// Moves the active layer up or down in the list.
    pub fn move_layer(&mut self, up: bool) {
        self.step(|document| {
            let from = document.state.active;
            let to = if up { from + 1 } else { from.wrapping_sub(1) };
            if to < document.state.layers.len() {
                document.state.layers.swap(from, to);
                document.state.active = to;
            }
        });
    }

    /// Puts the active layer into the one below it.
    pub fn merge_down(&mut self) {
        if self.state.active == 0 {
            return;
        }
        self.step(|document| {
            let pair = document.state.active - 1..document.state.active + 1;
            let mut below = document.state.layers[pair.start].clone();
            // A hidden one still has its pixels.
            let shown: Vec<_> = document.state.layers[pair]
                .iter()
                .map(|layer| Layer {
                    visible: true,
                    ..layer.clone()
                })
                .collect();
            below.image = Arc::new(document.flatten(&shown));
            document.state.layers.remove(document.state.active);
            document.state.active -= 1;
            let active = document.state.active;
            document.state.layers[active] = below;
        });
    }

    /// Moves the pixels of the active layer over the model. Those that go over the edge at the top or bottom are lost,
    /// to the left and right they go around the body part.
    pub fn nudge(&mut self, right: i32, down: i32) {
        self.step(|document| {
            let old = document.active_layer().image.clone();
            let layout = document.layout.clone();
            let image = document.image_mut();
            for limb in Limb::ALL {
                for outer in [false, true] {
                    // Next to each other in the texture, in the order right, front, left, back.
                    let around: Vec<_> = layout
                        .faces
                        .iter()
                        .filter(|face| {
                            face.limb == limb && face.outer == outer && !matches!(face.side, Side::Top | Side::Bottom)
                        })
                        .collect();
                    let (Some(x), Some(width)) = (
                        around.iter().map(|face| face.x).min(),
                        Some(around.iter().map(|face| face.width).sum::<u32>()),
                    ) else {
                        continue;
                    };
                    let (y, height) = (around[0].y, around[0].height);
                    for row in 0..height {
                        for column in 0..width {
                            let from_x = (column as i32 - right).rem_euclid(width as i32) as u32;
                            let from_y = row as i32 - down;
                            let color = if (0..height as i32).contains(&from_y) {
                                *old.get_pixel(x + from_x, y + from_y as u32)
                            } else {
                                EMPTY
                            };
                            image.put_pixel(x + column, y + row, color);
                        }
                    }
                }
            }
        });
    }

    /// Swaps the left and right of the active layer.
    pub fn flip(&mut self) {
        self.step(|document| {
            let old = document.active_layer().image.clone();
            let layout = document.layout.clone();
            let image = document.image_mut();
            for texel in layout.used() {
                if let Some(other) = layout.mirrored(texel) {
                    set(image, texel, get(&old, other));
                }
            }
        });
    }

    /// Changes the arms of all layers.
    pub fn set_slim(&mut self, slim: bool) {
        if slim == self.state.slim {
            return;
        }
        self.step(|document| {
            document.state.slim = slim;
            for layer in &mut document.state.layers {
                layer.image = Arc::new(texture::convert_arms(&layer.image, slim));
            }
            // The pixels are somewhere else now.
            document.state.selection = None;
            document.layout = Arc::new(Layout::new(slim));
        });
    }

    // Changing colours

    pub fn adjustment(&self) -> Adjustment {
        self.adjustment
    }

    /// Shows other colours on the active layer, or on what's selected of it.
    pub fn set_adjustment(&mut self, adjustment: Adjustment) {
        if self.adjustment != adjustment {
            self.end_stroke();
            self.adjustment = adjustment;
            self.revision = new_revision();
        }
    }

    /// Makes the colours that are shown the real ones.
    pub fn apply_adjustment(&mut self) {
        if self.adjustment == Adjustment::default() {
            return;
        }
        let before = self.state.clone();
        let adjusted = self.adjusted();
        self.adjustment = Adjustment::default();
        self.state.layers[self.state.active].image = Arc::new(adjusted);
        self.remember(before);
    }

    fn adjusted(&self) -> RgbaImage {
        let mut image = (*self.active_layer().image).clone();
        for (index, pixel) in image.pixels_mut().enumerate() {
            if pixel[3] > 0 && self.state.selection.as_ref().is_none_or(|selection| selection[index]) {
                *pixel = Rgba(self.adjustment.apply(pixel.0));
            }
        }
        image
    }

    // The result

    fn flatten(&self, layers: &[Layer]) -> RgbaImage {
        let mut skin = texture::empty();
        for layer in layers.iter().filter(|layer| layer.visible) {
            if layer.clears_below {
                let is_used = |limb: Limb| {
                    self.layout
                        .faces
                        .iter()
                        .any(|face| face.limb == limb && face.texels().any(|texel| get(&layer.image, texel)[3] > 0))
                };
                for limb in Limb::ALL.into_iter().filter(|limb| is_used(*limb)) {
                    for face in self.layout.faces.iter().filter(|face| face.limb == limb && face.outer) {
                        face.texels().for_each(|texel| set(&mut skin, texel, EMPTY));
                    }
                }
            }
            for (below, top) in skin.pixels_mut().zip(layer.image.pixels()) {
                blend(below, top.0);
            }
        }
        skin
    }

    /// All layers together, as they are shown.
    pub fn composite(&self) -> RgbaImage {
        if self.adjustment == Adjustment::default() {
            return self.flatten(&self.state.layers);
        }
        let mut layers = self.state.layers.clone();
        layers[self.state.active].image = Arc::new(self.adjusted());
        self.flatten(&layers)
    }

    /// The skin for the game, which shows body pixels that aren't filled as black.
    pub fn export(&self) -> RgbaImage {
        let mut skin = self.composite();
        for y in 0..skin.height() {
            for x in 0..skin.width() {
                match self.layout.face(texel(x, y)) {
                    None => skin.put_pixel(x, y, EMPTY),
                    Some(face) if !face.outer => {
                        let pixel = skin.get_pixel_mut(x, y);
                        if pixel[3] == 0 {
                            *pixel = Rgba([0, 0, 0, 255]);
                        }
                        pixel[3] = 255;
                    },
                    Some(_) => {},
                }
            }
        }
        skin
    }

    /// How many body pixels the game will show black.
    pub fn missing(&self, composite: &RgbaImage) -> usize {
        self.layout
            .faces
            .iter()
            .filter(|face| !face.outer)
            .flat_map(|face| face.texels())
            .filter(|texel| get(composite, *texel)[3] == 0)
            .count()
    }

    pub fn save_draft(&self) -> DraftDocument {
        DraftDocument {
            slim: self.state.slim,
            active: self.state.active,
            layers: self
                .state
                .layers
                .iter()
                .map(|layer| DraftLayer {
                    name: layer.name.clone(),
                    png: hex::encode(texture::write(&layer.image)),
                    visible: layer.visible,
                    clears_below: layer.clears_below,
                })
                .collect(),
        }
    }

    pub fn from_draft(draft: &DraftDocument) -> Option<Self> {
        let layers = draft
            .layers
            .iter()
            .map(|layer| {
                let image = texture::read(&hex::decode(&layer.png).ok()?)?;
                Some(Layer {
                    visible: layer.visible,
                    clears_below: layer.clears_below,
                    ..Layer::new(layer.name.clone(), image)
                })
            })
            .collect::<Option<Vec<_>>>()?;
        (draft.active < layers.len()).then(|| Self::with_layers(layers, draft.active, draft.slim))
    }
}

/// The document as it's kept on disk, so nothing is lost when Pandora is closed.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DraftDocument {
    slim: bool,
    active: usize,
    layers: Vec<DraftLayer>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DraftLayer {
    name: Arc<str>,
    png: String,
    visible: bool,
    clears_below: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin_editor::texture::blank;

    const RED: Color = [200, 0, 0, 255];
    const FACE: Texel = 8 * 64 + 8;
    /// The same place on the outer layer.
    const HAT: Texel = 8 * 64 + 40;

    fn brush(size: u32) -> Brush {
        Brush {
            color: RED,
            size,
            mirror: false,
            strength: 5.0,
            shift_hue: false,
        }
    }

    fn document() -> Document {
        Document::new("Skin".into(), blank(false), false)
    }

    fn count(image: &RgbaImage, color: Color) -> usize {
        image.pixels().filter(|pixel| pixel.0 == color).count()
    }

    fn stroke(document: &mut Document, tool: Tool, texels: &[Texel], brush: &Brush) {
        document.start_stroke();
        texels.iter().for_each(|texel| document.paint(tool, *texel, brush));
        document.end_stroke();
    }

    #[test]
    fn a_stroke_is_one_step() {
        let mut document = document();
        let before = document.composite();
        stroke(&mut document, Tool::Pencil, &[FACE, FACE + 1, FACE + 2], &brush(1));
        assert_eq!(count(&document.composite(), RED), 3);
        document.undo();
        assert_eq!(document.composite(), before);
        assert!(!document.can_undo());
        document.redo();
        assert_eq!(count(&document.composite(), RED), 3);
        // The same again changes nothing, so there's nothing to undo.
        stroke(&mut document, Tool::Pencil, &[FACE], &brush(1));
        document.undo();
        assert!(!document.can_undo());
    }

    #[test]
    fn the_brush_stays_on_its_side_and_can_be_mirrored() {
        let mut document = document();
        stroke(&mut document, Tool::Pencil, &[FACE], &brush(3));
        assert_eq!(count(&document.composite(), RED), 4);
        let mirrored = Brush {
            mirror: true,
            ..brush(3)
        };
        stroke(&mut document, Tool::Pencil, &[FACE], &mirrored);
        assert_eq!(count(&document.composite(), RED), 8);
        assert_eq!(document.composite().get_pixel(15, 8).0, RED);
    }

    #[test]
    fn shading_changes_a_pixel_once_per_stroke() {
        let mut document = document();
        let before = get(&document.composite(), FACE);
        stroke(&mut document, Tool::Darken, &[FACE, FACE, FACE], &brush(1));
        assert_eq!(get(&document.composite(), FACE).0, shade(before.0, -1.0, false));
        // There's nothing to shade on an empty pixel.
        stroke(&mut document, Tool::Lighten, &[HAT], &brush(1));
        assert_eq!(get(&document.composite(), HAT), EMPTY);
    }

    #[test]
    fn filling_goes_around_corners_but_not_further() {
        let mut document = document();
        document.fill(Scope::Area, FACE, &brush(1));
        // The whole head without the eyes.
        assert_eq!(count(&document.composite(), RED), 384 - 4);
        document.undo();
        document.fill(Scope::Side, FACE, &brush(1));
        assert_eq!(count(&document.composite(), RED), 64);
        document.undo();
        document.fill(Scope::Limb, HAT, &brush(1));
        assert_eq!(count(&document.composite(), RED), 384);
        document.undo();
        document.fill(Scope::Color, FACE, &brush(1));
        assert_eq!(count(&document.composite(), RED), 1632 - 4);
    }

    #[test]
    fn only_the_selection_is_painted() {
        let mut document = document();
        document.select(Scope::Side, FACE, &brush(1), true);
        document.select(Scope::Brush, FACE, &brush(1), false);
        document.fill(Scope::Limb, FACE, &brush(1));
        assert_eq!(count(&document.composite(), RED), 63);
        stroke(&mut document, Tool::Pencil, &[FACE], &brush(1));
        assert_eq!(count(&document.composite(), RED), 63);
        document.selection_to_layer("Mask".into());
        assert_eq!((document.layers().len(), document.active()), (2, 1));
        assert_eq!(count(&document.active_layer().image, RED), 63);
        assert_eq!(count(&document.layers()[0].image, RED), 0);
        assert_eq!(count(&document.composite(), RED), 63);
        assert!(document.selection().is_none());
    }

    fn hat(texel: Texel) -> RgbaImage {
        let mut hat = texture::empty();
        set(&mut hat, texel, Rgba(RED));
        hat
    }

    #[test]
    fn a_hat_goes_on_a_skin() {
        let mut document = document();
        let hair = Brush {
            color: [90, 60, 30, 255],
            ..brush(1)
        };
        document.fill(Scope::Limb, HAT, &hair);
        let jacket = texel(20, 36);
        document.fill(Scope::Limb, jacket, &hair);
        document.add_part("Hat".into(), &hat(HAT), false, false);
        assert_eq!(count(&document.composite(), hair.color), 383 + 352);
        // The hair comes off, the jacket doesn't.
        document.toggle_clears_below();
        assert_eq!(count(&document.composite(), hair.color), 352);
        assert_eq!(get(&document.composite(), HAT).0, RED);
        document.merge_down();
        assert_eq!(document.layers().len(), 1);
        assert_eq!(count(&document.composite(), hair.color), 352);
        document.undo();
        document.toggle_visible(1);
        assert_eq!(count(&document.composite(), hair.color), 384 + 352);
    }

    #[test]
    fn parts_get_the_arms_of_the_skin() {
        let mut slim = Document::new("Skin".into(), blank(true), true);
        // The last pixel of the classic sleeve's back.
        slim.add_part("Sleeve".into(), &hat(texel(55, 36)), false, false);
        assert_eq!(slim.composite().get_pixel(53, 36).0, RED);
        slim.set_slim(false);
        assert_eq!(slim.composite().get_pixel(55, 36).0, RED);
        assert_eq!(slim.missing(&slim.composite()), 0);
        slim.undo();
        assert!(slim.slim() && slim.layout().face(texel(55, 36)).is_none());
    }

    #[test]
    fn layers_move_over_the_model() {
        let mut document = document();
        document.add_part("Hat".into(), &hat(HAT), false, false);
        document.nudge(0, 1);
        assert_eq!(get(&document.composite(), HAT + 64).0, RED);
        document.nudge(-1, 0);
        assert_eq!(get(&document.composite(), HAT + 64 - 1).0, RED);
        // Around the back, and to the same place again.
        for _ in 0..32 {
            document.nudge(1, 0);
        }
        assert_eq!(get(&document.composite(), HAT + 64 - 1).0, RED);
        document.flip();
        assert_eq!(count(&document.composite(), RED), 1);
        assert_eq!(get(&document.composite(), texel(48, 9)).0, RED);
        document.nudge(0, -2);
        assert_eq!(count(&document.composite(), RED), 0);
    }

    #[test]
    fn colors_are_changed_when_they_are_applied() {
        let mut document = document();
        document.add_part("Hat".into(), &hat(HAT), false, false);
        document.set_adjustment(Adjustment {
            hue: 120.0,
            ..Default::default()
        });
        let green = [0, 200, 0, 255];
        assert_eq!(
            (count(&document.composite(), green), count(&document.active_layer().image, green)),
            (1, 0)
        );
        document.undo();
        assert_eq!(count(&document.composite(), RED), 1);
        document.set_adjustment(Adjustment {
            hue: 120.0,
            ..Default::default()
        });
        // Any other step applies them.
        document.nudge(1, 0);
        assert_eq!(get(&document.composite(), HAT + 1).0, green);
        document.undo();
        document.undo();
        assert_eq!(get(&document.composite(), HAT).0, RED);
    }

    #[test]
    fn the_game_gets_a_complete_skin() {
        let mut document = Document::new("Skin".into(), texture::empty(), false);
        assert_eq!(document.missing(&document.composite()), 1632);
        document.fill(
            Scope::Limb,
            HAT,
            &Brush {
                color: [0, 0, 255, 100],
                ..brush(1)
            },
        );
        let skin = document.export();
        assert_eq!(get(&skin, FACE).0, [0, 0, 0, 255]);
        assert_eq!(get(&skin, HAT).0, [0, 0, 255, 100]);
        assert_eq!(*skin.get_pixel(0, 0), EMPTY);
        let png = texture::write(&skin);
        assert_eq!(
            crate::skin_renderer::determine_skin_variant(&png),
            Some(schema::minecraft_profile::SkinVariant::Classic)
        );
        document.set_slim(true);
        let png = texture::write(&document.export());
        assert_eq!(
            crate::skin_renderer::determine_skin_variant(&png),
            Some(schema::minecraft_profile::SkinVariant::Slim)
        );
    }

    #[test]
    fn a_draft_keeps_the_layers() {
        let mut document = document();
        document.add_part("Hat".into(), &hat(HAT), false, true);
        let draft = serde_json::to_string(&document.save_draft()).unwrap();
        let restored = Document::from_draft(&serde_json::from_str(&draft).unwrap()).unwrap();
        assert_eq!(restored.layers(), document.layers());
        assert_eq!((restored.active(), restored.slim()), (1, false));
        assert!(Document::from_draft(&DraftDocument::default()).is_none());
    }
}
