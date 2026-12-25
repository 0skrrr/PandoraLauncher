//! The pixel look from the design system: stepped corners, two-pixel borders, bevels and hard
//! shadows, all sized and coloured by the active theme.
//!
//! GPUI has no clip paths, so a stepped corner is drawn as a cross of two rectangles: one full
//! width but `pixel-step` shorter at the top and bottom, one full height but `pixel-step`
//! narrower at the sides. The missing square in each corner is the step. A border is a cross
//! in the border colour with the fill's cross inset by `border-width` on top, which leaves the
//! inner corner pixel in the border colour, so the stepped border stays continuous.
//!
//! A theme with `pixel-step: 0` gets plain rounded rectangles with soft shadows
//! instead, so every piece built from [`Frame`] follows the theme either way.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme, try_parse_color};

use crate::theme_file::ThemeExtras;

/// A colour from the theme file by token name, such as `bevel-light`.
pub fn token_color(key: &str, cx: &App) -> Option<Hsla> {
    parse_color_text(ThemeExtras::get(cx).token(key)?.trim())
}

/// A size from the theme file by token name, such as `control-h`.
pub fn token_px(key: &str, fallback: f32, cx: &App) -> Pixels {
    px(ThemeExtras::get(cx)
        .token(key)
        .and_then(|v| v.trim().trim_end_matches("px").trim().parse().ok())
        .unwrap_or(fallback))
}

/// A shadow token (`2px 2px 0 rgba(0,0,0,0.45)`) as offset x, offset y, blur and colour.
pub fn token_shadow(key: &str, cx: &App) -> Option<(f32, f32, f32, Hsla)> {
    let value = ThemeExtras::get(cx).token(key)?.to_string();
    let color_start = value.find("rgb").or_else(|| value.find('#'))?;
    let (sizes, color) = value.split_at(color_start);
    let sizes: Vec<f32> = sizes.split_whitespace().filter_map(|s| s.trim_end_matches("px").parse().ok()).collect();
    let color = parse_color_text(color.trim())?;
    Some((*sizes.first()?, *sizes.get(1)?, sizes.get(2).copied().unwrap_or(0.0), color))
}

pub fn parse_color_text(value: &str) -> Option<Hsla> {
    if let Some(inner) = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
        .and_then(|v| v.strip_suffix(')'))
    {
        let parts: Vec<f32> = inner.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if parts.len() >= 3 {
            let a = parts.get(3).copied().unwrap_or(1.0);
            return Some(
                Rgba {
                    r: parts[0] / 255.0,
                    g: parts[1] / 255.0,
                    b: parts[2] / 255.0,
                    a,
                }
                .into(),
            );
        }
        return None;
    }
    try_parse_color(value).ok()
}

/// The display font (titles, buttons, navigation, tabs, labels), falling back to the body font.
pub fn display_font(cx: &App) -> SharedString {
    ThemeExtras::get(cx)
        .font_display
        .clone()
        .unwrap_or_else(|| cx.theme().font_family.clone())
}

/// Whether the theme draws stepped pixel corners.
pub fn is_pixel(cx: &App) -> bool {
    ThemeExtras::get(cx).pixel_step > 0.0
}

/// Colours for one state (normal, hover or pressed) of a frame.
#[derive(Clone, Copy, Default)]
pub struct FrameColors {
    pub fill: Option<Hsla>,
    pub border: Option<Hsla>,
    /// Light line along the top edge, inside the border.
    pub bevel_top: Option<Hsla>,
    /// Dark band along the bottom edge, inside the border.
    pub bevel_bottom: Option<Hsla>,
}

/// A box drawn the theme's way. Children go on top of the frame.
#[derive(Clone)]
pub struct Frame {
    pub normal: FrameColors,
    pub hover: Option<FrameColors>,
    pub pressed: Option<FrameColors>,
    /// Shadow token to use, such as `shadow-sm`. `None` for no shadow.
    pub shadow: Option<&'static str>,
    /// Use `radius-lg` instead of `radius` in themes with round corners.
    pub large: bool,
}

impl Frame {
    pub fn new(normal: FrameColors) -> Self {
        Self {
            normal,
            hover: None,
            pressed: None,
            shadow: None,
            large: false,
        }
    }

    pub fn hover(mut self, colors: FrameColors) -> Self {
        self.hover = Some(colors);
        self
    }

    pub fn pressed(mut self, colors: FrameColors) -> Self {
        self.pressed = Some(colors);
        self
    }

    pub fn shadow(mut self, token: &'static str) -> Self {
        self.shadow = Some(token);
        self
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// Builds the frame around `content`. `group` names the element whose hover and press
    /// change the frame's colours, usually the clickable element the frame belongs to.
    pub fn render(self, group: impl Into<SharedString>, content: impl IntoElement, cx: &App) -> Div {
        let group: SharedString = group.into();
        let extras = ThemeExtras::get(cx);
        if extras.pixel_step <= 0.0 {
            let width = px(extras.border_width);
            return self.render_smooth(group, width, content, cx);
        }
        self.decorate(group, div().flex().flex_col(), cx).child(content)
    }

    /// Draws the frame's layers into `element`, which must have no children yet: add the
    /// content to the returned element afterwards, so it stays on top. Pixel themes only;
    /// use [`Frame::render`] where a theme may turn the pixel corners off.
    pub fn decorate(self, group: impl Into<SharedString>, element: Div, cx: &App) -> Div {
        let group: SharedString = group.into();
        let extras = ThemeExtras::get(cx);
        let step = px(extras.pixel_step);
        let width = px(extras.border_width);
        let mut frame = element.relative();

        // Hard shadow: the same cross, offset.
        if let Some((x, y, _, color)) = self.shadow.and_then(|token| token_shadow(token, cx)) {
            frame = frame.children(cross_at(step, px(0.0), px(x), px(y)).map(|layer| layer.bg(color)));
        }

        // Border, then fill inset by the border width.
        let inset = if self.normal.border.is_some() { width } else { px(0.0) };
        if let Some(border) = self.normal.border {
            let (hover, pressed) = (self.hover.and_then(|c| c.border), self.pressed.and_then(|c| c.border));
            let [a, b] = cross(step, px(0.0));
            frame = frame.child(states(a.bg(border), "border-a", &group, hover, pressed)).child(states(
                b.bg(border),
                "border-b",
                &group,
                hover,
                pressed,
            ));
        }
        if let Some(fill) = self.normal.fill {
            let (hover, pressed) = (self.hover.and_then(|c| c.fill), self.pressed.and_then(|c| c.fill));
            let [a, b] = cross(step, inset);
            frame = frame.child(states(a.bg(fill), "fill-a", &group, hover, pressed)).child(states(
                b.bg(fill),
                "fill-b",
                &group,
                hover,
                pressed,
            ));
        }

        // Bevels: a line along the top and a band along the bottom, kept inside the steps.
        let bevel = step;
        if let Some(top) = self.normal.bevel_top {
            let pressed = self.pressed.map(|c| c.bevel_top.unwrap_or(transparent_black()));
            frame = frame.child(states(
                div().absolute().top(inset).left(inset + step).right(inset + step).h(bevel).bg(top),
                "bevel-top",
                &group,
                self.hover.and_then(|c| c.bevel_top),
                pressed,
            ));
        }
        if let Some(bottom) = self.normal.bevel_bottom {
            let pressed = self.pressed.map(|c| c.bevel_bottom.unwrap_or(transparent_black()));
            let hover = self.hover.and_then(|c| c.bevel_bottom);
            frame = frame
                .child(states(
                    div().absolute().bottom(inset + step).left(inset).right(inset).h(bevel).bg(bottom),
                    "bevel-bottom-a",
                    &group,
                    hover,
                    pressed,
                ))
                .child(states(
                    div().absolute().bottom(inset).left(inset + step).right(inset + step).h(step).bg(bottom),
                    "bevel-bottom-b",
                    &group,
                    hover,
                    pressed,
                ));
        }

        frame
    }

    /// The same box for themes without pixel corners: rounded, thin border, soft shadow.
    fn render_smooth(self, group: SharedString, width: Pixels, content: impl IntoElement, cx: &App) -> Div {
        let radius = if self.large {
            cx.theme().radius_lg
        } else {
            cx.theme().radius
        };
        let mut frame = div().relative().rounded(radius);
        if let Some(fill) = self.normal.fill {
            frame = frame.bg(fill);
        }
        if let Some(border) = self.normal.border {
            frame = frame.border(width).border_color(border);
        }
        if let Some((x, y, blur, color)) = self.shadow.and_then(|token| token_shadow(token, cx)) {
            frame = frame.shadow(vec![BoxShadow {
                color,
                offset: point(px(x), px(y)),
                blur_radius: px(blur),
                spread_radius: px(0.0),
                inset: false,
            }]);
        }
        let hover = self.hover;
        let pressed = self.pressed;
        frame
            .when_some(hover, |this, colors| {
                this.group_hover(group.clone(), move |style| {
                    let style = if let Some(fill) = colors.fill {
                        style.bg(fill)
                    } else {
                        style
                    };
                    if let Some(border) = colors.border {
                        style.border_color(border)
                    } else {
                        style
                    }
                })
            })
            .when_some(pressed.and_then(|colors| colors.fill), |this, fill| {
                this.child(
                    div()
                        .id("pressed")
                        .absolute()
                        .inset_0()
                        .rounded(radius)
                        .group_active(group.clone(), move |style| style.bg(fill)),
                )
            })
            .child(div().relative().size_full().child(content))
    }
}

/// The two rectangles of a stepped-corner box, inset by `inset` from the parent.
fn cross(step: Pixels, inset: Pixels) -> [Div; 2] {
    cross_at(step, inset, px(0.0), px(0.0))
}

/// [`cross`], moved by `dx` and `dy`.
fn cross_at(step: Pixels, inset: Pixels, dx: Pixels, dy: Pixels) -> [Div; 2] {
    [
        div()
            .absolute()
            .top(inset + step + dy)
            .bottom(inset + step - dy)
            .left(inset + dx)
            .right(inset - dx),
        div()
            .absolute()
            .top(inset + dy)
            .bottom(inset - dy)
            .left(inset + step + dx)
            .right(inset + step - dx),
    ]
}

fn states(
    layer: Div,
    id: &'static str,
    group: &SharedString,
    hover: Option<Hsla>,
    pressed: Option<Hsla>,
) -> Stateful<Div> {
    layer
        .id(id)
        .when_some(hover, |this, color| this.group_hover(group.clone(), move |style| style.bg(color)))
        .when_some(pressed, |this, color| this.group_active(group.clone(), move |style| style.bg(color)))
}

/// Makes a clickable element reachable with Tab, with the theme's focus ring while the keyboard
/// is in use. GPUI turns Enter and Space on a focused element into a click.
pub fn keyboard_focus(element: Stateful<Div>, id: ElementId, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let handle = window.use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let ringed = handle.is_focused(window) && window.last_input_was_keyboard();
    let ring = token_color("focus", cx).unwrap_or(cx.theme().ring);
    // An outline around the element: a shadow would show through see-through ones.
    element.relative().track_focus(&handle).when(ringed, |this| {
        this.child(
            div()
                .absolute()
                .top(px(-2.0))
                .bottom(px(-2.0))
                .left(px(-2.0))
                .right(px(-2.0))
                .border_2()
                .border_color(ring),
        )
    })
}

/// Moves what places `inner` in its parent (width, flex, margin, opacity) to `outer`, so
/// a widget can be put in a frame without changing the layout around it.
pub fn move_layout(inner: &mut StyleRefinement, outer: &mut StyleRefinement) {
    outer.size.width = inner.size.width.take();
    outer.min_size.width = inner.min_size.width.take();
    outer.max_size.width = inner.max_size.width.take();
    outer.flex_grow = inner.flex_grow.take();
    outer.flex_shrink = inner.flex_shrink.take();
    outer.flex_basis = inner.flex_basis.take();
    outer.margin = std::mem::take(&mut inner.margin);
    outer.opacity = inner.opacity.take();
}
