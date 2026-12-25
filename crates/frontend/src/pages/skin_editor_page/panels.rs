//! What's right of the skin: the tool's options and colours, or the layers and skin parts.

use std::sync::Arc;

use bridge::skin_parts::{SkinPart, SkinPartChange};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Selectable, Sizable,
    button::Button,
    h_flex,
    input::Input,
    menu::{DropdownMenu, PopupMenuItem},
    slider::Slider,
    v_flex,
};
use image::RgbaImage;

use super::{
    ByValue as _, SkinEditorPage,
    canvas::{Drag, to_render_image},
    save_png,
};
use crate::{
    component::{
        pixel::{Frame, FrameColors, keyboard_focus, token_color},
        pixel_button::{PixelButton as _, PxButtonKind},
        pixel_field::PixelField,
        pixel_tabs::PxSegmented,
        pixel_toggle::PxToggle,
    },
    icon::PandoraIcon,
    labelled,
    modals::skin_part,
    skin_editor::{
        color::{Adjustment, Color, Hsv, palette, shades},
        document::{Document, Scope, Tool},
        texture::{self, Piece},
    },
    skin_renderer::edit::{Camera, Layout, Scene, Surface, View},
};

const SQUARE_HEIGHT: Pixels = px(130.0);
const PART: Pixels = px(82.0);

/// Where a colour is chosen by dragging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorField {
    /// Saturation and brightness.
    Square,
    Hue,
    Alpha,
}

/// The parts that come with Pandora.
fn starter_parts() -> [(&'static str, &'static [u8]); 8] {
    macro_rules! part {
        ($name:literal) => {
            include_bytes!(concat!("../../../../../assets/images/skin_parts/", $name, ".png"))
        };
    }
    [
        (t::skin_editor::parts::beanie(), part!("beanie")),
        (t::skin_editor::parts::cap(), part!("cap")),
        (t::skin_editor::parts::crown(), part!("crown")),
        (t::skin_editor::parts::headphones(), part!("headphones")),
        (t::skin_editor::parts::glasses(), part!("glasses")),
        (t::skin_editor::parts::beard(), part!("beard")),
        (t::skin_editor::parts::scarf(), part!("scarf")),
        (t::skin_editor::parts::hoodie(), part!("hoodie")),
    ]
}

/// A skin part as it's shown in the list. Its arms are always the wide ones.
pub struct ShownPart {
    pub name: Arc<str>,
    pub image: RgbaImage,
    pub picture: Arc<RenderImage>,
    /// One of the user, and not one that comes with Pandora.
    own: bool,
}

/// The part on a grey player, as close as the part allows.
pub fn part_picture(part: &RgbaImage, slim: bool, width: Pixels, height: Pixels, scale: f32) -> Arc<RenderImage> {
    let layout = Layout::new(slim);
    let pieces = Piece::in_image(part, &layout);
    let (zoom, pan) = if pieces.iter().all(|piece| matches!(piece, Piece::Hat | Piece::Head)) {
        (2.3, (0.0, 0.72))
    } else if !pieces.contains(&Piece::Trousers) && !pieces.contains(&Piece::Legs) {
        (1.6, (0.0, 0.3))
    } else {
        (1.1, (0.0, 0.0))
    };
    let camera = Camera {
        yaw: 25.0,
        pitch: 10.0,
        zoom,
        pan,
    };
    let view = View {
        camera,
        surface: Surface::Both,
        flat: false,
        spread: false,
        grid: false,
        hidden: 0,
    };
    let [width, height] = [width, height].map(|side| (side.as_f32() * scale) as u32);
    to_render_image(Scene::new(&layout, view, width, height).draw(&texture::on_mannequin(part, slim), None, 1.0))
}

pub fn shown_parts(own: Vec<SkinPart>) -> Vec<ShownPart> {
    let show = |name: Arc<str>, png: &[u8], own| {
        let image = texture::read(png)?;
        Some(ShownPart {
            name,
            picture: part_picture(&image, false, PART, PART, 2.0),
            image,
            own,
        })
    };
    own.into_iter()
        .filter_map(|part| show(part.name, &part.png, true))
        .chain(starter_parts().into_iter().filter_map(|(name, png)| show(name.into(), png, false)))
        .collect()
}

fn hsla(color: Color) -> Hsla {
    let [r, g, b, a] = color.map(|value| value as f32 / 255.0);
    Rgba { r, g, b, a }.into()
}

impl SkinEditorPage {
    // Painting

    pub(super) fn drag_color(
        &mut self,
        field: ColorField,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.color_bounds[field as usize];
        let x = ((position.x - bounds.left()) / bounds.size.width.max(px(1.0))).clamp(0.0, 1.0);
        let y = ((position.y - bounds.top()) / bounds.size.height.max(px(1.0))).clamp(0.0, 1.0);
        match field {
            ColorField::Square => self.set_color(
                Hsv {
                    saturation: x,
                    value: 1.0 - y,
                    ..self.color
                },
                window,
                cx,
            ),
            ColorField::Hue => self.set_color(
                Hsv {
                    hue: (x * 360.0).min(359.9),
                    ..self.color
                },
                window,
                cx,
            ),
            ColorField::Alpha => {
                self.alpha = (x * 255.0).round().max(1.0) as u8;
                self.set_color(self.color, window, cx);
            },
        }
    }

    /// A field with a mark at `x` and `y`, which go from 0 to 1.
    fn render_color_field(
        &self,
        field: ColorField,
        content: impl IntoElement,
        x: f32,
        y: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let page = cx.entity();
        let measure = canvas(
            move |bounds, _, cx| page.update(cx, |page, _| page.color_bounds[field as usize] = bounds),
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let mark = div()
            .absolute()
            .left(relative(x))
            .ml(px(-4.0))
            .border_2()
            .border_color(white())
            .bg(black().opacity(0.25))
            .map(|this| match y {
                Some(y) => this.top(relative(y)).mt(px(-4.0)).size(px(8.0)),
                None => this.top(px(-2.0)).bottom(px(-2.0)).w(px(8.0)),
            })
            .shadow_xs();
        div()
            .id(("color-field", field as usize))
            .relative()
            .w_full()
            .cursor(CursorStyle::Crosshair)
            .child(content)
            .child(measure)
            .child(mark)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |page, event: &MouseDownEvent, window, cx| {
                    page.drag = Some(Drag::Color(field));
                    page.drag_color(field, event.position, window, cx);
                }),
            )
    }

    fn render_swatches(&self, id: &'static str, size: Pixels, colors: Vec<Color>, cx: &mut Context<Self>) -> Div {
        let border = token_color("border-strong", cx).unwrap_or(cx.theme().border);
        let chosen = token_color("text", cx).unwrap_or(cx.theme().foreground);
        let current = self.rgba();
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(colors.into_iter().enumerate().map(|(index, color)| {
                div()
                    .id((id, index))
                    .size(size)
                    .bg(hsla(color))
                    .border_2()
                    .cursor_pointer()
                    .border_color(if color == current { chosen } else { border })
                    .hover(|this| this.border_color(chosen))
                    .on_click(cx.listener(move |page, _, window, cx| page.choose_color(color, window, cx)))
            }))
    }

    fn render_scopes(
        &self,
        scopes: &[Scope],
        chosen: Scope,
        choose: fn(&mut Self, Scope),
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex().flex_wrap().gap_1().children(scopes.iter().map(|scope| {
            let scope = *scope;
            let label = match scope {
                Scope::Brush => t::skin_editor::scope::brush(),
                Scope::Area => t::skin_editor::scope::area(),
                Scope::Side => t::skin_editor::scope::side(),
                Scope::Limb => t::skin_editor::scope::limb(),
                Scope::Color => t::skin_editor::scope::color(),
            };
            Button::new(("scope", scope as usize))
                .label(label)
                .small()
                .compact()
                .selected(scope == chosen)
                .on_click(cx.listener(move |page, _, _, cx| {
                    choose(page, scope);
                    cx.notify();
                }))
                .pixel(PxButtonKind::Secondary)
        }))
    }

    fn render_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex().w_full().justify_between().gap_2().child(div().text_sm().child(label)).child(
            PxToggle::new(id).checked(on).on_click(cx.listener(move |page, _, _, cx| {
                toggle(page, cx);
                cx.notify();
            })),
        )
    }

    fn render_tool_options(&self, cx: &mut Context<Self>) -> Div {
        let selecting = self.tool == Tool::Select;
        let has_size = self.tool.has_brush() || (selecting && self.select_scope == Scope::Brush);
        let has_selection = self.session.read(cx).document.selection().is_some();
        v_flex()
            .w_full()
            .gap_3()
            .when(self.tool == Tool::Fill, |this| {
                this.child(labelled(
                    t::skin_editor::fill_what(),
                    self.render_scopes(
                        &[Scope::Area, Scope::Side, Scope::Limb, Scope::Color],
                        self.fill_scope,
                        |page, scope| page.fill_scope = scope,
                        cx,
                    ),
                ))
            })
            .when(selecting, |this| {
                this.child(labelled(
                    t::skin_editor::select_what(),
                    self.render_scopes(
                        &[Scope::Brush, Scope::Area, Scope::Side, Scope::Limb, Scope::Color],
                        self.select_scope,
                        |page, scope| page.select_scope = scope,
                        cx,
                    ),
                ))
            })
            .when(has_size, |this| {
                this.child(labelled(
                    t::skin_editor::size(),
                    PxSegmented::new("brush-size")
                        .item("1", None)
                        .item("2", None)
                        .item("3", None)
                        .item("4", None)
                        .selected(self.size as usize - 1)
                        .on_select(
                            cx.listener(|page, index: &usize, _, cx| {
                                page.size = *index as u32 + 1;
                                cx.notify();
                            })
                            .by_value(),
                        ),
                ))
            })
            .when(self.tool == Tool::AutoTone, |this| {
                this.child(labelled(t::skin_editor::strength(), Slider::new(&self.strength)))
            })
            .when(matches!(self.tool, Tool::AutoTone | Tool::Darken | Tool::Lighten), |this| {
                this.child(self.render_toggle(
                    "shift-hue",
                    t::skin_editor::shift_hue(),
                    self.shift_hue,
                    |page, _| page.shift_hue ^= true,
                    cx,
                ))
            })
            .when(has_selection, |this| {
                let action = |id: &'static str, label: &'static str, act: fn(&mut Document), cx: &mut Context<Self>| {
                    Button::new(id)
                        .label(label)
                        .small()
                        .compact()
                        .on_click(cx.listener(move |page, _, _, cx| page.change(cx, act)))
                        .pixel(PxButtonKind::Secondary)
                };
                this.child(labelled(
                    t::skin_editor::selection::title(),
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(action(
                            "selection-layer",
                            t::skin_editor::selection::to_layer(),
                            |document| {
                                document.selection_to_layer(t::skin_editor::new_layer().into());
                            },
                            cx,
                        ))
                        .child(
                            Button::new("selection-part")
                                .label(t::skin_editor::parts::save())
                                .small()
                                .compact()
                                .on_click(cx.listener(|page, _, window, cx| page.save_as_part(window, cx)))
                                .pixel(PxButtonKind::Secondary),
                        )
                        .child(action(
                            "selection-erase",
                            t::skin_editor::selection::erase(),
                            Document::erase_selected,
                            cx,
                        ))
                        .child(action(
                            "selection-none",
                            t::skin_editor::selection::clear(),
                            Document::clear_selection,
                            cx,
                        )),
                ))
            })
    }

    pub(super) fn render_paint(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let color = self.color;
        let pure = hsla(
            Hsv {
                saturation: 1.0,
                value: 1.0,
                ..color
            }
            .color(255),
        );
        let gradient = |angle, from: Hsla, to: Hsla| {
            linear_gradient(angle, linear_color_stop(from, 0.0), linear_color_stop(to, 1.0))
        };
        let square = div()
            .relative()
            .w_full()
            .h(SQUARE_HEIGHT)
            .bg(gradient(90.0, white(), pure))
            .child(div().absolute().size_full().bg(gradient(180.0, black().opacity(0.0), black())));
        let hues = h_flex().w_full().h(px(14.0)).children((0..6).map(|index| {
            let hue = |index: i32| {
                hsla(
                    Hsv {
                        hue: (index * 60 % 360) as f32,
                        saturation: 1.0,
                        value: 1.0,
                    }
                    .color(255),
                )
            };
            div().flex_1().h_full().bg(gradient(90.0, hue(index), hue(index + 1)))
        }));
        let opaque = hsla(color.color(255));
        let alphas = div().w_full().h(px(14.0)).bg(gradient(90.0, opaque.opacity(0.0), opaque));

        let composite = self.composite(cx);
        let recent = self.session.read(cx).recent.clone();
        v_flex()
            .w_full()
            .gap_4()
            .child(self.render_tool_options(cx))
            .child(
                v_flex()
                    .w_full()
                    .gap_3()
                    .child(self.render_color_field(
                        ColorField::Square,
                        square,
                        color.saturation,
                        Some(1.0 - color.value),
                        cx,
                    ))
                    .child(self.render_color_field(ColorField::Hue, hues, color.hue / 360.0, None, cx))
                    .child(labelled(
                        t::skin_editor::opacity(),
                        self.render_color_field(ColorField::Alpha, alphas, self.alpha as f32 / 255.0, None, cx),
                    ))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(32.0))
                                    .flex_none()
                                    .bg(hsla(self.rgba()))
                                    .border_2()
                                    .border_color(token_color("border-strong", cx).unwrap_or(cx.theme().border)),
                            )
                            .child(div().flex_1().child(Input::new(&self.hex).pixel_field(cx))),
                    ),
            )
            .child(labelled(
                t::skin_editor::shades(),
                self.render_swatches("shade", px(28.0), shades(self.rgba()).to_vec(), cx),
            ))
            .when(!recent.is_empty(), |this| {
                this.child(labelled(t::skin_editor::recent(), self.render_swatches("recent", px(24.0), recent, cx)))
            })
            .child(labelled(
                t::skin_editor::skin_colors(),
                self.render_swatches("in-skin", px(24.0), palette(&composite, 18), cx),
            ))
    }

    // Layers

    fn render_layer_list(&self, cx: &mut Context<Self>) -> Div {
        let document = &self.session.read(cx).document;
        let active = document.active();
        let layers: Vec<_> = document
            .layers()
            .iter()
            .map(|layer| (layer.name.clone(), layer.visible))
            .enumerate()
            .collect();
        let theme = cx.theme();
        let selected = token_color("bg-active", cx).unwrap_or(theme.list_active);
        let hover = token_color("bg-hover", cx).unwrap_or(theme.list_hover);
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        // The highest one is on top, like on the skin.
        v_flex().w_full().border_2().border_color(border).children(layers.into_iter().rev().map(
            |(index, (name, visible))| {
                h_flex()
                    .id(("layer", index))
                    .w_full()
                    .h(px(36.0))
                    .pl_1()
                    .pr_2()
                    .gap_2()
                    .cursor_pointer()
                    .map(|this| {
                        if index == active {
                            this.bg(selected)
                        } else {
                            this.hover(move |this| this.bg(hover))
                        }
                    })
                    .child(
                        Button::new(("layer-eye", index))
                            .icon(if visible { PandoraIcon::Eye } else { PandoraIcon::EyeOff })
                            .small()
                            .tooltip(if visible {
                                t::skin_editor::hide_layer()
                            } else {
                                t::skin_editor::show_layer()
                            })
                            .on_click(cx.listener(move |page, _, _, cx| {
                                cx.stop_propagation();
                                page.change(cx, |document| document.toggle_visible(index));
                            }))
                            .pixel(PxButtonKind::Ghost),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(!visible, |this| this.text_color(muted))
                            .child(SharedString::from(name)),
                    )
                    .on_click(
                        cx.listener(move |page, _, _, cx| page.change(cx, |document| document.choose_layer(index))),
                    )
            },
        ))
    }

    pub(super) fn render_layers(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let document = &self.session.read(cx).document;
        let (active, count) = (document.active(), document.layers().len());
        let clears_below = document.active_layer().clears_below;
        let is_adjusted = document.adjustment() != Adjustment::default();

        let action = |id: &'static str,
                      icon,
                      tooltip: &'static str,
                      enabled: bool,
                      act: fn(&mut Document),
                      cx: &mut Context<Self>| {
            Button::new(id)
                .w(px(30.0))
                .icon(icon)
                .small()
                .tooltip(tooltip)
                .disabled(!enabled)
                .on_click(cx.listener(move |page, _, _, cx| page.change(cx, act)))
                .pixel_if(enabled, PxButtonKind::Ghost)
        };
        let actions = h_flex()
            .w_full()
            .flex_wrap()
            .gap_0p5()
            .child(action(
                "add-layer",
                PandoraIcon::Plus,
                t::skin_editor::add_layer(),
                true,
                |document| document.add_layer(t::skin_editor::new_layer().into()),
                cx,
            ))
            .child(action(
                "layer-up",
                PandoraIcon::ChevronUp,
                t::skin_editor::layer_up(),
                active + 1 < count,
                |document| document.move_layer(true),
                cx,
            ))
            .child(action(
                "layer-down",
                PandoraIcon::ChevronDown,
                t::skin_editor::layer_down(),
                active > 0,
                |document| document.move_layer(false),
                cx,
            ))
            .child(action(
                "merge-layer",
                PandoraIcon::Layers,
                t::skin_editor::merge_down(),
                active > 0,
                Document::merge_down,
                cx,
            ))
            .child(action(
                "flip-layer",
                PandoraIcon::FlipHorizontal2,
                t::skin_editor::flip(),
                true,
                Document::flip,
                cx,
            ))
            .child(action(
                "delete-layer",
                PandoraIcon::Trash2,
                t::skin_editor::delete_layer(),
                count > 1,
                Document::delete_layer,
                cx,
            ));
        let nudge = h_flex()
            .gap_0p5()
            .child(action(
                "nudge-left",
                PandoraIcon::ArrowLeft,
                t::skin_editor::nudge(),
                true,
                |document| document.nudge(-1, 0),
                cx,
            ))
            .child(action(
                "nudge-right",
                PandoraIcon::ArrowRight,
                t::skin_editor::nudge(),
                true,
                |document| document.nudge(1, 0),
                cx,
            ))
            .child(action(
                "nudge-up",
                PandoraIcon::ArrowUp,
                t::skin_editor::nudge(),
                true,
                |document| document.nudge(0, -1),
                cx,
            ))
            .child(action(
                "nudge-down",
                PandoraIcon::ArrowDown,
                t::skin_editor::nudge(),
                true,
                |document| document.nudge(0, 1),
                cx,
            ));

        let labels = [
            t::skin_editor::hue(),
            t::skin_editor::saturation(),
            t::skin_editor::brightness(),
        ];
        let sliders = v_flex()
            .w_full()
            .gap_2()
            .children(self.adjust.iter().zip(labels).map(|(slider, label)| {
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(div().w(px(84.0)).flex_none().text_sm().child(label))
                    .child(div().flex_1().child(Slider::new(slider)))
            }))
            .when(is_adjusted, |this| {
                this.child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("reset-colors")
                                .label(t::common::reset())
                                .small()
                                .compact()
                                .on_click(cx.listener(|page, _, _, cx| {
                                    page.change(cx, |document| document.set_adjustment(Adjustment::default()));
                                }))
                                .pixel(PxButtonKind::Ghost),
                        )
                        .child(
                            Button::new("apply-colors")
                                .label(t::skin_editor::apply())
                                .small()
                                .compact()
                                .on_click(cx.listener(|page, _, _, cx| {
                                    page.change(cx, Document::apply_adjustment);
                                }))
                                .pixel(PxButtonKind::Secondary),
                        ),
                )
            });

        v_flex()
            .w_full()
            .gap_4()
            .child(v_flex().w_full().gap_1().child(self.render_layer_list(cx)).child(actions))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(div().text_sm().child(t::skin_editor::nudge_layer()))
                    .child(nudge),
            )
            // The lowest layer has nothing below it.
            .when(active > 0, |this| {
                this.child(self.render_toggle(
                    "clears-below",
                    t::skin_editor::clears_below(),
                    clears_below,
                    |page, cx| {
                        page.change(cx, Document::toggle_clears_below);
                    },
                    cx,
                ))
            })
            .child(labelled(t::skin_editor::recolor(), sliders))
    }

    // Skin parts

    fn save_as_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change(cx, Document::apply_adjustment);
        let document = &self.session.read(cx).document;
        let layer = document.active_layer();
        let (image, name) = ((*layer.image).clone(), layer.name.clone());
        let source = skin_part::Source {
            image,
            slim: document.slim(),
            selection: document.selection().cloned(),
        };
        skin_part::open_from_layer(source, name, cx.weak_entity(), window, cx);
    }

    pub(super) fn render_parts(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let add = |id: &'static str, label: &'static str| Button::new(id).label(label).small().compact();
        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t::skin_editor::parts::about()),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        add("part-from-layer", t::skin_editor::parts::save())
                            .on_click(cx.listener(|page, _, window, cx| page.save_as_part(window, cx)))
                            .pixel(PxButtonKind::Secondary),
                    )
                    .child(
                        add("part-from-skin", t::skin_editor::parts::from_skin())
                            .on_click(cx.listener(|page, _, window, cx| {
                                skin_part::open_from_skin(None, page.data.clone(), cx.weak_entity(), window, cx);
                            }))
                            .pixel(PxButtonKind::Secondary),
                    )
                    .child(
                        add("part-from-file", t::skin_editor::parts::from_file())
                            .on_click(cx.listener(|page, _, window, cx| page.import_parts(window, cx)))
                            .pixel(PxButtonKind::Secondary),
                    ),
            )
            .child(
                h_flex().w_full().items_start().flex_wrap().gap_2().children(
                    (0..self.parts.len()).map(|index| self.render_part(index, window, cx)).collect::<Vec<_>>(),
                ),
            )
    }

    fn render_part(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let part = &self.parts[index];
        let theme = cx.theme();
        let fill = token_color("bg-elevated", cx).unwrap_or(theme.background);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let border_hover = token_color("border-strong", cx).unwrap_or(theme.muted_foreground);
        let colors = |border| FrameColors {
            fill: Some(fill),
            border: Some(border),
            ..Default::default()
        };
        let group = SharedString::from(format!("skin-part-{index}"));
        let picture = div().size(PART).child(img(part.picture.clone()).size_full());
        let frame = Frame::new(colors(border)).hover(colors(border_hover)).render(group.clone(), picture, cx);

        let page = cx.entity();
        let name = part.name.clone();
        let menu = part.own.then(|| {
            div().absolute().top_1().right_1().occlude().child(
                Button::new(("part-menu", index))
                    .icon(PandoraIcon::Ellipsis)
                    .xsmall()
                    .pixel(PxButtonKind::Ghost)
                    .dropdown_menu(move |menu, window, _| {
                        let item = |label: &'static str,
                                    act: fn(
                            &mut SkinEditorPage,
                            Arc<str>,
                            &mut Window,
                            &mut Context<SkinEditorPage>,
                        )| {
                            let name = name.clone();
                            PopupMenuItem::new(label).on_click(
                                window.listener_for(&page, move |page, _, window, cx| {
                                    act(page, name.clone(), window, cx)
                                }),
                            )
                        };
                        menu.item(item(t::skin_editor::parts::rename(), |_, name, window, cx| {
                            skin_part::open_rename(name, cx.weak_entity(), window, cx)
                        }))
                        .item(item(t::skin_editor::save_file(), |page, name, window, cx| {
                            if let Some(part) = page.parts.iter().find(|part| part.own && part.name == name) {
                                save_png(&name, texture::write(&part.image), window, cx);
                            }
                        }))
                        .item(item(t::skin_editor::parts::delete(), |page, name, _, cx| {
                            page.change_parts(Some(SkinPartChange::Delete { name }), cx)
                        }))
                    }),
            )
        });

        let id = ElementId::from(("skin-part", index));
        let part = div()
            .id(id.clone())
            .group(group)
            .relative()
            .w(PART)
            .flex_none()
            .cursor_pointer()
            .child(frame)
            .child(div().pt_0p5().text_sm().truncate().child(SharedString::from(part.name.clone())))
            .on_click(cx.listener(move |page, _, _, cx| {
                if let Some(part) = page.parts.get(index) {
                    let (name, image) = (part.name.clone(), part.image.clone());
                    page.add_part(name, &image, false, cx);
                }
            }))
            .children(menu);
        keyboard_focus(part, id, window, cx)
    }
}
