//! The skin in the middle of the page, and what the mouse does.

use std::sync::Arc;

use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme as _, button::Button, h_flex, v_flex};
use image::RgbaImage;

use super::{ICON_BUTTON, START, SkinEditorPage};
use crate::{
    component::{
        pixel::token_color,
        pixel_button::{PixelButton as _, PxButtonKind},
    },
    icon::PandoraIcon,
    skin_editor::{
        document::{Scope, Tool},
        texture,
    },
    skin_renderer::edit::{Camera, Limb, Scene, Surface, Texel, View},
};

const PREVIEW: Size<Pixels> = Size {
    width: px(64.0),
    height: px(116.0),
};
const MIN_ZOOM: f64 = 0.5;
const MAX_ZOOM: f64 = 12.0;

/// What the mouse does while a button is held.
#[derive(Clone, Copy, PartialEq)]
pub enum Drag {
    Rotate(Point<Pixels>),
    Move(Point<Pixels>),
    Stroke(Point<Pixels>),
    /// Selecting with the brush, or taking pixels out of the selection.
    Select {
        last: Point<Pixels>,
        add: bool,
    },
    /// One of the fields a colour is chosen in.
    Color(super::panels::ColorField),
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    revision: u64,
    view: View,
    width: u32,
    height: u32,
}

/// The drawn skin. It's drawn in the background, one picture at a time.
#[derive(Default)]
pub struct Picture {
    pub bounds: Bounds<Pixels>,
    /// All layers together, for this revision.
    composite: Option<(u64, Arc<RgbaImage>)>,
    drawn: Option<Key>,
    image: Option<Arc<RenderImage>>,
    /// The front and the back as in the game.
    previews: Vec<Arc<RenderImage>>,
    task: Option<Task<()>>,
}

impl Picture {
    pub fn drop_images(&mut self, cx: &mut App) {
        for image in self.image.take().into_iter().chain(self.previews.drain(..)) {
            cx.drop_image(image, None);
        }
    }
}

pub fn to_render_image(mut image: RgbaImage) -> Arc<RenderImage> {
    for pixel in image.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(image)]))
}

impl SkinEditorPage {
    pub(super) fn composite(&mut self, cx: &App) -> Arc<RgbaImage> {
        let document = &self.session.read(cx).document;
        match &self.picture.composite {
            Some((revision, composite)) if *revision == document.revision() => composite.clone(),
            _ => {
                let composite = Arc::new(document.composite());
                self.picture.composite = Some((document.revision(), composite.clone()));
                composite
            },
        }
    }

    /// Draws the skin again if it isn't the one that's shown.
    fn draw(&mut self, scale: f32, cx: &mut Context<Self>) {
        let size = self.picture.bounds.size;
        let (width, height) = ((size.width.as_f32() * scale) as u32, (size.height.as_f32() * scale) as u32);
        let document = &self.session.read(cx).document;
        let key = Key {
            revision: document.revision(),
            view: self.view,
            width,
            height,
        };
        if self.picture.task.is_some() || self.picture.drawn == Some(key) || width == 0 || height == 0 {
            return;
        }
        let new_previews = self.picture.drawn.is_none_or(|drawn| drawn.revision != key.revision);
        let (layout, selection) = (document.layout().clone(), document.selection().cloned());
        let composite = self.composite(cx);
        let drawing = cx.background_spawn(async move {
            let image =
                Scene::new(&layout, key.view, width, height).draw(&composite, selection.as_deref(), scale as f64);
            let previews = new_previews.then(|| {
                [25.0, -155.0].map(|yaw| {
                    let camera = Camera {
                        yaw,
                        pitch: 8.0,
                        ..START
                    };
                    let view = View {
                        camera,
                        surface: Surface::Both,
                        flat: false,
                        spread: false,
                        grid: false,
                        hidden: 0,
                    };
                    let [width, height] = [PREVIEW.width, PREVIEW.height].map(|side| (side.as_f32() * scale) as u32);
                    to_render_image(Scene::new(&layout, view, width, height).draw(&composite, None, scale as f64))
                })
            });
            (to_render_image(image), previews)
        });
        self.picture.task = Some(cx.spawn(async move |page, cx| {
            let (image, previews) = drawing.await;
            _ = page.update(cx, |page, cx| {
                let picture = &mut page.picture;
                picture.task = None;
                picture.drawn = Some(key);
                if let Some(old) = picture.image.replace(image) {
                    cx.drop_image(old, None);
                }
                if let Some(previews) = previews {
                    for old in std::mem::replace(&mut picture.previews, previews.to_vec()) {
                        cx.drop_image(old, None);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Calls `find` with the skin as it's on the screen, and the place of the pointer in it.
    fn at<R>(&self, position: Point<Pixels>, cx: &App, find: impl FnOnce(&Scene, f64, f64) -> R) -> R {
        let bounds = self.picture.bounds;
        let position = position - bounds.origin;
        let layout = self.session.read(cx).document.layout();
        let scene =
            Scene::new(layout, self.view, bounds.size.width.as_f32() as u32, bounds.size.height.as_f32() as u32);
        find(&scene, position.x.as_f32() as f64, position.y.as_f32() as f64)
    }

    fn paintable_at(&self, position: Point<Pixels>, cx: &App) -> Option<Texel> {
        self.at(position, cx, |scene, x, y| scene.paintable_at(x, y))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.end_drag(cx);
        let position = event.position;
        let texel = self.paintable_at(position, cx);
        self.drag = match event.button {
            MouseButton::Middle => Some(Drag::Move(position)),
            MouseButton::Left if texel.is_some() && !self.moving_camera => {
                self.use_tool(position, texel, event.modifiers.alt, window, cx)
            },
            _ if event.modifiers.shift || self.view.flat => Some(Drag::Move(position)),
            _ => Some(Drag::Rotate(position)),
        };
        cx.notify();
    }

    fn use_tool(
        &mut self,
        position: Point<Pixels>,
        texel: Option<Texel>,
        alt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Drag> {
        let texel = texel?;
        let brush = self.brush(cx);
        if self.tool == Tool::Select {
            let scope = self.select_scope;
            if scope == Scope::Brush {
                self.change(cx, |document| {
                    document.start_stroke();
                    document.select(scope, texel, &brush, !alt);
                });
                return Some(Drag::Select {
                    last: position,
                    add: !alt,
                });
            }
            self.change(cx, |document| document.select(scope, texel, &brush, !alt));
            return None;
        }
        if self.tool == Tool::Picker || alt {
            let composite = self.composite(cx);
            if let Some(texel) = self.at(position, cx, |scene, x, y| scene.visible_at(x, y, &composite)) {
                self.choose_color(texture::get(&composite, texel).0, window, cx);
            }
            if self.tool == Tool::Picker {
                self.tool = self.previous_tool;
            }
            return None;
        }

        if matches!(self.tool, Tool::Pencil | Tool::AutoTone | Tool::Fill) {
            self.session.update(cx, |session, _| session.use_color(brush.color));
        }
        let (tool, scope) = (self.tool, self.fill_scope);
        self.change(cx, |document| {
            // Painting on something hidden would look like nothing happens.
            if !document.active_layer().visible {
                document.toggle_visible(document.active());
            }
            if tool == Tool::Fill {
                document.fill(scope, texel, &brush);
            } else {
                document.start_stroke();
                document.paint(tool, texel, &brush);
            }
        });
        (tool != Tool::Fill).then_some(Drag::Stroke(position))
    }

    pub(super) fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let position = event.position;
        if event.pressed_button.is_none() && self.drag.is_some() {
            // It was released outside the window.
            self.end_drag(cx);
        }
        match self.drag {
            None => {
                let hover = self.picture.bounds.contains(&position).then(|| self.paintable_at(position, cx)).flatten();
                if hover != self.hover {
                    self.hover = hover;
                    cx.notify();
                }
                return;
            },
            Some(Drag::Rotate(last)) => {
                let moved = position - last;
                self.turn(moved.x.as_f32() as f64 * 0.6, moved.y.as_f32() as f64 * 0.6);
                self.drag = Some(Drag::Rotate(position));
            },
            Some(Drag::Move(last)) => {
                let (moved, height) = (position - last, self.picture.bounds.size.height.as_f32().max(1.0));
                let pan = &mut self.view.camera.pan;
                pan.0 = (pan.0 + (moved.x.as_f32() / height) as f64).clamp(-MAX_ZOOM, MAX_ZOOM);
                pan.1 = (pan.1 + (moved.y.as_f32() / height) as f64).clamp(-MAX_ZOOM, MAX_ZOOM);
                self.drag = Some(Drag::Move(position));
            },
            Some(Drag::Stroke(last)) => {
                let (tool, brush) = (self.tool, self.brush(cx));
                let texels = self.texels_between(last, position, cx);
                self.hover = self.paintable_at(position, cx);
                self.change(cx, |document| texels.into_iter().for_each(|texel| document.paint(tool, texel, &brush)));
                self.drag = Some(Drag::Stroke(position));
            },
            Some(Drag::Select { last, add }) => {
                let brush = self.brush(cx);
                let texels = self.texels_between(last, position, cx);
                self.hover = self.paintable_at(position, cx);
                self.change(cx, |document| {
                    texels.into_iter().for_each(|texel| document.select(Scope::Brush, texel, &brush, add))
                });
                self.drag = Some(Drag::Select { last: position, add });
            },
            Some(Drag::Color(field)) => self.drag_color(field, position, window, cx),
        }
        cx.notify();
    }

    /// The pixels the pointer went over, also when it moved fast.
    fn texels_between(&self, from: Point<Pixels>, to: Point<Pixels>, cx: &App) -> Vec<Texel> {
        let moved = to - from;
        let steps = (moved.x.as_f32().abs().max(moved.y.as_f32().abs()) / 2.0).ceil().max(1.0);
        let origin = self.picture.bounds.origin;
        self.at(from, cx, |scene, _, _| {
            let mut texels: Vec<_> = (1..=steps as u32)
                .filter_map(|step| {
                    let place = from + moved * (step as f32 / steps) - origin;
                    scene.paintable_at(place.x.as_f32() as f64, place.y.as_f32() as f64)
                })
                .collect();
            texels.dedup();
            texels
        })
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        if matches!(self.drag.take(), Some(Drag::Stroke(_) | Drag::Select { .. })) {
            self.change(cx, |document| document.end_stroke());
        }
    }

    /// Zooms in on the place under the pointer.
    fn scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let bounds = self.picture.bounds;
        let camera = &mut self.view.camera;
        let factor = (event.delta.pixel_delta(px(40.0)).y.as_f32() as f64 / 250.0).exp();
        let zoom = (camera.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let factor = zoom / camera.zoom;
        let height = bounds.size.height.as_f32().max(1.0) as f64;
        let from_middle = event.position - bounds.center();
        let (x, y) = (from_middle.x.as_f32() as f64 / height, from_middle.y.as_f32() as f64 / height);
        camera.pan = (x + (camera.pan.0 - x) * factor, y + (camera.pan.1 - y) * factor);
        camera.zoom = zoom;
        self.hover = None;
        cx.stop_propagation();
        cx.notify();
    }

    fn paint_canvas(&mut self, bounds: Bounds<Pixels>, outline: Hsla, window: &mut Window, cx: &mut Context<Self>) {
        self.picture.bounds = bounds;
        self.draw(window.scale_factor(), cx);
        if let Some(image) = &self.picture.image {
            _ = window.paint_image(bounds, bounds, Default::default(), image.clone(), 0, false);
        }
        let Some(hover) = self.hover else { return };
        let brush = self.brush(cx);
        let has_brush = self.tool.has_brush() || (self.tool == Tool::Select && self.select_scope == Scope::Brush);
        let document = &self.session.read(cx).document;
        let texels = if has_brush {
            document.brush_texels(hover, &brush)
        } else {
            vec![hover]
        };
        let corners: Vec<_> = self.at(bounds.origin, cx, |scene, _, _| {
            texels.into_iter().filter_map(|texel| scene.outline(texel)).collect()
        });
        // Dark below light, to be visible on every colour.
        for (width, color) in [(3.0, black().opacity(0.6)), (1.0, outline)] {
            let mut path = PathBuilder::stroke(px(width));
            for corners in &corners {
                path.add_polygon(&corners.map(|(x, y)| bounds.origin + point(px(x as f32), px(y as f32))), true);
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
    }

    pub(super) fn render_canvas(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let composite = self.composite(cx);
        let document = &self.session.read(cx).document;
        let missing = document.missing(&composite);
        let place = self.hover.and_then(|texel| document.layout().face(texel)).map(|face| match face.limb {
            Limb::Head => t::skin_editor::limb::head(),
            Limb::Body => t::skin_editor::limb::body(),
            Limb::RightArm => t::skin_editor::limb::right_arm(),
            Limb::LeftArm => t::skin_editor::limb::left_arm(),
            Limb::RightLeg => t::skin_editor::limb::right_leg(),
            Limb::LeftLeg => t::skin_editor::limb::left_leg(),
        });
        let layer = document.active_layer().name.clone();
        let status = match place {
            Some(place) => t::skin_editor::painting_at(&layer, place),
            None => t::skin_editor::painting(&layer),
        };

        let page = cx.entity();
        let outline = white();
        let picture = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                page.update(cx, |page, cx| page.paint_canvas(bounds, outline, window, cx));
            },
        )
        .size_full();
        let cursor = match self.drag {
            Some(Drag::Rotate(_) | Drag::Move(_)) => CursorStyle::ClosedHand,
            _ if self.moving_camera || self.hover.is_none() => CursorStyle::OpenHand,
            _ => CursorStyle::Crosshair,
        };
        let turn = |id: &'static str, icon, yaw: f64, tooltip: &'static str, cx: &mut Context<Self>| {
            Button::new(id)
                .w(ICON_BUTTON)
                .icon(icon)
                .tooltip(tooltip)
                .on_click(cx.listener(move |page, _, _, cx| {
                    page.turn(yaw, 0.0);
                    cx.notify();
                }))
                .pixel(PxButtonKind::Ghost)
        };
        let camera = h_flex()
            .gap_1()
            .when(!self.view.flat, |this| {
                this.child(turn("turn-left", PandoraIcon::ChevronLeft, -45.0, t::skin_editor::turn_left(), cx))
                    .child(turn("turn-right", PandoraIcon::ChevronRight, 45.0, t::skin_editor::turn_right(), cx))
            })
            .child(
                Button::new("reset-view")
                    .w(ICON_BUTTON)
                    .icon(PandoraIcon::RefreshCcw)
                    .tooltip(t::skin_editor::reset_view())
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.view.camera = START;
                        cx.notify();
                    }))
                    .pixel(PxButtonKind::Ghost),
            );

        let picture = div()
            .id("canvas")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .cursor(cursor)
            .child(picture)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_scroll_wheel(cx.listener(Self::scroll));
        let previews = v_flex().flex_none().p_2().gap_2().children(
            self.picture
                .previews
                .iter()
                .map(|image| img(image.clone()).w(PREVIEW.width).h(PREVIEW.height)),
        );
        v_flex()
            .size_full()
            .child(h_flex().flex_1().min_h_0().w_full().items_start().child(picture).child(previews))
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .p_1()
                    .pl_3()
                    .gap_3()
                    .justify_between()
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(muted).child(if missing > 0 {
                        t::skin_editor::missing(missing).into()
                    } else {
                        status
                    }))
                    .child(camera),
            )
    }
}
