//! The design system's Button: primary, secondary, ghost and danger, in two sizes,
//! drawn with [`Frame`] so it follows the theme's corners, borders, bevels and fonts.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme, Icon};

use crate::{
    component::pixel::{Frame, FrameColors, display_font, is_pixel, token_color, token_px},
    icon::PandoraIcon,
};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum PxButtonKind {
    /// The one main action on a screen, such as Play.
    Primary,
    #[default]
    Secondary,
    /// Quiet actions next to others, and icon-only buttons.
    Ghost,
    Danger,
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct PxButton {
    id: ElementId,
    kind: PxButtonKind,
    label: Option<SharedString>,
    icon: Option<PandoraIcon>,
    large: bool,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl PxButton {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), kind: PxButtonKind::Secondary, label: None, icon: None, large: false, disabled: false, on_click: None }
    }

    pub fn primary(mut self) -> Self {
        self.kind = PxButtonKind::Primary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.kind = PxButtonKind::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.kind = PxButtonKind::Danger;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: PandoraIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

/// The colours of each kind of button in its normal, hover and pressed states.
fn frames(kind: PxButtonKind, cx: &App) -> (Frame, Hsla) {
    let theme = cx.theme();
    let color = |key: &str, fallback: Hsla| token_color(key, cx).unwrap_or(fallback);
    let transparent = transparent_black();
    let bevel_light = color("bevel-light", transparent);
    let bevel_dark = color("bevel-dark", transparent);
    let pressed_bevel = FrameColors { bevel_top: Some(bevel_dark), bevel_bottom: None, ..Default::default() };

    match kind {
        PxButtonKind::Primary => {
            let accent = color("accent", theme.primary);
            let normal = FrameColors { fill: Some(accent), border: None, bevel_top: Some(bevel_light), bevel_bottom: Some(color("accent-shade", theme.primary_active)) };
            let hover = FrameColors { fill: Some(color("accent-hover", accent)), ..normal };
            (Frame::new(normal).hover(hover).pressed(FrameColors { fill: Some(accent), ..pressed_bevel }), color("accent-text", theme.primary_foreground))
        },
        PxButtonKind::Secondary => {
            let normal = FrameColors {
                fill: Some(color("bg-elevated", theme.secondary)),
                border: Some(color("border-strong", theme.border)),
                bevel_top: Some(bevel_light),
                bevel_bottom: Some(bevel_dark),
            };
            let hover = FrameColors { fill: Some(color("bg-active", theme.secondary_hover)), ..normal };
            (Frame::new(normal).hover(hover).pressed(FrameColors { fill: hover.fill, border: normal.border, ..pressed_bevel }), color("text", theme.foreground))
        },
        PxButtonKind::Ghost => {
            let normal = FrameColors { fill: Some(transparent), ..Default::default() };
            let hover = FrameColors { fill: Some(color("bg-hover", theme.accent)), ..Default::default() };
            (Frame::new(normal).hover(hover).pressed(FrameColors { fill: Some(color("bg-active", theme.accent)), ..Default::default() }), color("text-muted", theme.muted_foreground))
        },
        PxButtonKind::Danger => {
            let normal = FrameColors { fill: Some(color("danger-soft", theme.danger.opacity(0.15))), border: None, bevel_top: None, bevel_bottom: Some(bevel_dark) };
            (Frame::new(normal).pressed(pressed_bevel), color("danger", theme.danger))
        },
    }
}

impl RenderOnce for PxButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (frame, text_color) = frames(self.kind, cx);
        let pixel = is_pixel(cx);
        let height = if self.large { token_px("control-h-lg", 40.0, cx) } else { token_px("control-h", 32.0, cx) };
        let padding = if self.large { token_px("space-5", 24.0, cx) } else { token_px("space-3", 12.0, cx) };
        let icon_only = self.label.is_none();
        let group: SharedString = format!("px-button-{:?}", self.id).into();

        let icon_size = if pixel { px(24.0) } else { px(16.0) };
        let base = if pixel { frame.clone().decorate(group.clone(), h_flex_center(), cx) } else { h_flex_center() };
        let content = base
            .id("content")
            .h(height)
            .when(!icon_only, |this| this.px(padding))
            .when(icon_only, |this| this.w(height))
            .gap(token_px("space-2", 8.0, cx))
            .font_family(display_font(cx))
            .text_size(if self.large { px(17.0) } else { px(15.0) })
            .font_weight(FontWeight::MEDIUM)
            .text_color(text_color)
            .whitespace_nowrap()
            // Filled buttons have a 4px band at the bottom, so their content sits 2px higher.
            .when(pixel && matches!(self.kind, PxButtonKind::Primary | PxButtonKind::Secondary | PxButtonKind::Danger), |this| this.pb(px(2.0)))
            .when(pixel && !self.disabled, |this| this.group_active(group.clone(), |style| style.mt(px(2.0))))
            .when_some(self.icon, |this, icon| this.child(Icon::new(icon).size(icon_size).flex_none()))
            .when_some(self.label, |this, label| this.child(div().flex_none().child(label)));

        let on_click = self.on_click;
        let root = if pixel { div().flex().child(content) } else { frame.render(group.clone(), content, cx) };
        root
            .id(self.id)
            .group(group)
            .flex_none()
            .when(self.disabled, |this| this.opacity(0.45))
            .when(!self.disabled, |this| this.cursor_pointer())
            .when_some(on_click.filter(|_| !self.disabled), |this, handler| this.on_click(move |event, window, cx| handler(event, window, cx)))
    }
}

fn h_flex_center() -> Div {
    div().flex().flex_row().items_center().justify_center()
}

/// Draws a gpui-component [`gpui_component::button::Button`] the way [`PxButton`] looks, for
/// buttons that need what only that widget has (menus, tooltips, loading). In pixel themes the
/// button keeps its behaviour but loses its own fill and border, and sits in the frame of
/// `kind`; other themes get the button unchanged.
pub trait PixelButton: Sized {
    fn pixel(self, kind: PxButtonKind, cx: &App) -> AnyElement;
}

impl PixelButton for gpui_component::button::Button {
    fn pixel(mut self, kind: PxButtonKind, cx: &App) -> AnyElement {
        use gpui_component::button::{ButtonCustomVariant, ButtonVariants};
        if !is_pixel(cx) {
            return self.into_any_element();
        }
        let (frame, text_color) = frames(kind, cx);
        let mut outer = h_flex_center().group("px-wrapped-button");
        {
            let inner = self.style();
            let wrap = outer.style();
            wrap.size.width = inner.size.width.take();
            wrap.min_size.width = inner.min_size.width.take();
            wrap.max_size.width = inner.max_size.width.take();
            wrap.flex_grow = inner.flex_grow.take();
            wrap.flex_shrink = inner.flex_shrink.take();
            wrap.flex_basis = inner.flex_basis.take();
            wrap.margin = std::mem::take(&mut inner.margin);
        }
        let clear = transparent_black();
        let variant = ButtonCustomVariant::new(cx).color(clear).foreground(text_color).hover(clear).active(clear).shadow(false);
        let button = self
            .custom(variant)
            .w_full()
            .font_family(display_font(cx))
            .font_weight(FontWeight::MEDIUM);
        frame.decorate("px-wrapped-button", outer, cx).child(button).into_any_element()
    }
}
