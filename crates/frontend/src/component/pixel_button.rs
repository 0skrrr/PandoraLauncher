//! The design system's Button: primary, secondary, ghost and danger, in two sizes,
//! drawn with [`Frame`] so it follows the theme's corners, borders, bevels and fonts.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme, Icon, Selectable,
    button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
    menu::DropdownMenu,
};

use crate::{
    component::pixel::{
        Frame, FrameColors, display_font, is_pixel, keyboard_focus, move_layout, token_color, token_px,
    },
    icon::PandoraIcon,
    theme_file::ThemeExtras,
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
        Self {
            id: id.into(),
            kind: PxButtonKind::Secondary,
            label: None,
            icon: None,
            large: false,
            disabled: false,
            on_click: None,
        }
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
    let pressed_bevel = FrameColors {
        bevel_top: Some(bevel_dark),
        bevel_bottom: None,
        ..Default::default()
    };

    match kind {
        PxButtonKind::Primary => {
            let accent = color("accent", theme.primary);
            let normal = FrameColors {
                fill: Some(accent),
                border: None,
                bevel_top: Some(bevel_light),
                bevel_bottom: Some(color("accent-shade", theme.primary_active)),
            };
            let hover = FrameColors {
                fill: Some(color("accent-hover", accent)),
                ..normal
            };
            // The bevel shows a press in pixel themes; a flat button needs a darker fill.
            let pressed = if is_pixel(cx) {
                accent
            } else {
                color("accent-shade", theme.primary_active)
            };
            (
                Frame::new(normal).hover(hover).pressed(FrameColors {
                    fill: Some(pressed),
                    ..pressed_bevel
                }),
                color("accent-text", theme.primary_foreground),
            )
        },
        PxButtonKind::Secondary => {
            let normal = FrameColors {
                fill: Some(color("bg-elevated", theme.secondary)),
                border: Some(color("border-strong", theme.border)),
                bevel_top: Some(bevel_light),
                bevel_bottom: Some(bevel_dark),
            };
            let hover = FrameColors {
                fill: Some(color("bg-active", theme.secondary_hover)),
                ..normal
            };
            (
                Frame::new(normal).hover(hover).pressed(FrameColors {
                    fill: hover.fill,
                    border: normal.border,
                    ..pressed_bevel
                }),
                color("text", theme.foreground),
            )
        },
        PxButtonKind::Ghost => {
            let normal = FrameColors {
                fill: Some(transparent),
                ..Default::default()
            };
            let hover = FrameColors {
                fill: Some(color("bg-hover", theme.accent)),
                ..Default::default()
            };
            (
                Frame::new(normal).hover(hover).pressed(FrameColors {
                    fill: Some(color("bg-active", theme.accent)),
                    ..Default::default()
                }),
                color("text-muted", theme.muted_foreground),
            )
        },
        PxButtonKind::Danger => {
            let normal = FrameColors {
                fill: Some(color("danger-soft", theme.danger.opacity(0.15))),
                border: None,
                bevel_top: None,
                bevel_bottom: Some(bevel_dark),
            };
            (Frame::new(normal).pressed(pressed_bevel), color("danger", theme.danger))
        },
    }
}

impl RenderOnce for PxButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (frame, text_color) = frames(self.kind, cx);
        let pixel = is_pixel(cx);
        let height = if self.large {
            token_px("control-h-lg", 40.0, cx)
        } else {
            token_px("control-h", 32.0, cx)
        };
        let padding = if self.large {
            token_px("space-5", 24.0, cx)
        } else {
            token_px("space-3", 12.0, cx)
        };
        let icon_only = self.label.is_none();
        let aria_label = self.label.clone();
        let group: SharedString = format!("px-button-{:?}", self.id).into();

        // Smooth frames add their border around the content, so take it off the height.
        let border = if frame.normal.border.is_some() {
            px(ThemeExtras::get(cx).border_width)
        } else {
            px(0.0)
        };
        let icon_size = if pixel { px(24.0) } else { px(16.0) };
        let base = if pixel {
            frame.clone().decorate(group.clone(), h_flex_center(), cx)
        } else {
            h_flex_center()
        };
        let content = base
            .id("content")
            .h(if pixel { height } else { height - border * 2.0 })
            .when(!icon_only, |this| this.px(padding))
            .when(icon_only, |this| this.w(height))
            // Pixel icons have empty space around the drawing already.
            .gap(if pixel { px(2.0) } else { token_px("space-2", 8.0, cx) })
            .font_family(display_font(cx))
            .text_size(match (pixel, self.large) {
                (true, true) => px(17.0),
                (true, false) | (false, true) => px(15.0),
                (false, false) => px(14.0),
            })
            .font_weight(FontWeight::MEDIUM)
            .text_color(text_color)
            .whitespace_nowrap()
            // Filled buttons have a 4px band at the bottom, so their content sits 2px higher.
            .when(
                pixel && matches!(self.kind, PxButtonKind::Primary | PxButtonKind::Secondary | PxButtonKind::Danger),
                |this| this.pb(px(2.0)),
            )
            .when(pixel && !self.disabled, |this| {
                this.group_active(group.clone(), |style| style.mt(px(2.0)))
            })
            .when_some(self.icon, |this, icon| this.child(Icon::new(icon).size(icon_size).flex_none()))
            .when_some(self.label, |this, label| this.child(div().flex_none().child(label)));

        let on_click = self.on_click;
        let root = if pixel {
            div().flex().child(content)
        } else {
            frame.render(group.clone(), content, cx)
        };
        let root = root.id(self.id.clone());
        let root = if self.disabled {
            root
        } else {
            keyboard_focus(root, self.id, window, cx)
        };
        root.role(Role::Button)
            .when_some(aria_label, |this, label| this.aria_label(label))
            .group(group)
            .flex_none()
            .when(self.disabled, |this| this.opacity(0.45))
            .when(!self.disabled, |this| this.cursor_pointer())
            .when_some(on_click.filter(|_| !self.disabled), |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            })
    }
}

fn h_flex_center() -> Div {
    div().flex().flex_row().items_center().justify_center()
}

/// The kind that matches a gpui-component variant. Pandora uses success for main actions.
impl From<ButtonVariant> for PxButtonKind {
    fn from(variant: ButtonVariant) -> Self {
        match variant {
            ButtonVariant::Primary | ButtonVariant::Success => Self::Primary,
            ButtonVariant::Danger => Self::Danger,
            ButtonVariant::Ghost | ButtonVariant::Link | ButtonVariant::Text => Self::Ghost,
            _ => Self::Secondary,
        }
    }
}

/// Draws a gpui-component [`Button`] the way [`PxButton`] looks, for buttons that need what only
/// that widget has (tooltips, loading, popovers). In pixel themes the button keeps its behaviour
/// but loses its own fill and border, and sits in the frame of `kind`; themes without pixel
/// corners only change its colours.
pub trait PixelButton: Sized {
    fn pixel(self, kind: impl Into<PxButtonKind>) -> FramedButton {
        self.pixel_if(true, kind)
    }

    /// [`PixelButton::pixel`] for a button that can be disabled: the frame can't read that from
    /// the button, so pass the same condition here.
    fn pixel_if(self, enabled: bool, kind: impl Into<PxButtonKind>) -> FramedButton;
}

impl PixelButton for Button {
    fn pixel_if(self, enabled: bool, kind: impl Into<PxButtonKind>) -> FramedButton {
        FramedButton {
            button: self,
            enabled,
            kind: kind.into(),
        }
    }
}

/// See [`PixelButton`].
#[derive(IntoElement)]
pub struct FramedButton {
    button: Button,
    enabled: bool,
    kind: PxButtonKind,
}

impl Selectable for FramedButton {
    fn selected(mut self, selected: bool) -> Self {
        self.button = self.button.selected(selected);
        self
    }

    fn is_selected(&self) -> bool {
        self.button.is_selected()
    }
}

// With these it can open a menu.
impl Styled for FramedButton {
    fn style(&mut self) -> &mut StyleRefinement {
        self.button.style()
    }
}

impl InteractiveElement for FramedButton {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.button.interactivity()
    }
}

impl DropdownMenu for FramedButton {}

impl RenderOnce for FramedButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            mut button,
            enabled,
            kind,
        } = self;
        if !is_pixel(cx) {
            // Themes with design tokens get the colours of PxButton, so both kinds match.
            // The rest keep gpui-component's own look.
            if !enabled || button.is_selected() || token_color("accent", cx).is_none() {
                return button.into_any_element();
            }
            let (frame, text_color) = frames(kind, cx);
            let normal = frame.normal.fill.unwrap_or(transparent_black());
            let hover = frame.hover.and_then(|c| c.fill).unwrap_or(normal);
            let pressed = frame.pressed.and_then(|c| c.fill).unwrap_or(hover);
            let variant = ButtonCustomVariant::new(cx)
                .color(normal)
                .foreground(text_color)
                .hover(hover)
                .active(pressed)
                .shadow(false);
            // A custom variant fades its resting colour, so set that one directly.
            let button = button.custom(variant).bg(normal).font_weight(FontWeight::MEDIUM);
            return match frame.normal.border {
                Some(border) => button.border_1().border_color(border).into_any_element(),
                None => button.into_any_element(),
            };
        }
        // The chosen button of a set is filled with the accent.
        let kind = if button.is_selected() {
            PxButtonKind::Primary
        } else {
            kind
        };
        let (mut frame, text_color) = frames(kind, cx);
        if !enabled {
            // A plain frame that doesn't respond to the pointer. The button dims its own text.
            (frame, _) = frames(PxButtonKind::Secondary, cx);
            frame.hover = None;
            frame.pressed = None;
        }

        let mut outer = h_flex_center().group("px-framed-button");
        let mut place = div();
        let inner = button.style();
        move_layout(inner, outer.style());
        if let Some(height) = inner.size.height.take() {
            outer.style().size.height = Some(height);
            inner.size.height = Some(relative(1.).into());
        }
        // The frame has to be `relative`, so an absolute button gets a box around it.
        place.style().position = inner.position.take();
        place.style().inset = std::mem::take(&mut inner.inset);
        let absolute = place.style().position == Some(Position::Absolute);

        let clear = transparent_black();
        let variant = ButtonCustomVariant::new(cx)
            .color(clear)
            .foreground(text_color)
            .hover(clear)
            .active(clear)
            .shadow(false);
        let button = button
            .custom(variant)
            .selected(false)
            .w_full()
            .font_family(display_font(cx))
            .font_weight(FontWeight::MEDIUM);
        let framed = frame
            .decorate("px-framed-button", outer, cx)
            .when(!enabled, |this| this.opacity(0.6))
            .child(button);
        if absolute {
            place.child(framed).into_any_element()
        } else {
            framed.into_any_element()
        }
    }
}
