//! The design system's Toggle: a small on/off switch. Off is a `bg-active` track with a
//! `text-muted` knob on the left; on is an `accent` track with an `accent-text` knob on the
//! right. Square with a bevel in pixel themes, a pill in others.

use std::rc::Rc;

use gpui::{prelude::FluentBuilder, *};
use gpui_component::ActiveTheme as _;

use crate::component::pixel::{is_pixel, keyboard_focus, token_color};

type ToggleHandler = Rc<dyn Fn(&bool, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct PxToggle {
    id: ElementId,
    checked: bool,
    disabled: bool,
    on_click: Option<ToggleHandler>,
}

impl PxToggle {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            checked: false,
            disabled: false,
            on_click: None,
        }
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called with the new value when clicked.
    pub fn on_click(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for PxToggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let pixel = is_pixel(cx);
        let track = if self.checked {
            token_color("accent", cx).unwrap_or(theme.primary)
        } else {
            token_color("bg-active", cx).unwrap_or(theme.switch)
        };
        let knob = if self.checked {
            token_color("accent-text", cx).unwrap_or(theme.primary_foreground)
        } else {
            token_color("text-muted", cx).unwrap_or(theme.muted_foreground)
        };
        let bevel = token_color("bevel-dark", cx);

        let (width, height, knob_size) = if pixel {
            (px(34.0), px(20.0), px(14.0))
        } else {
            (px(30.0), px(18.0), px(14.0))
        };
        let checked = self.checked;
        let knob = div().size(knob_size).bg(knob).when(!pixel, |this| this.rounded_full()).when_some(
            bevel.filter(|_| pixel),
            |this, bevel| {
                this.child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .child(div().h(px(2.0)).w_full().bg(bevel)),
                )
            },
        );

        let root = div().id(self.id.clone());
        let root = if self.disabled {
            root
        } else {
            keyboard_focus(root, self.id, window, cx)
        };
        root.role(Role::Switch)
            .aria_toggled(if checked { Toggled::True } else { Toggled::False })
            .flex()
            .flex_none()
            .w(width)
            .h(height)
            .p(px(if pixel { 3.0 } else { 2.0 }))
            .bg(track)
            .when(!pixel, |this| this.rounded_full())
            .when(checked, |this| this.justify_end())
            .when(self.disabled, |this| this.opacity(0.45))
            .when(!self.disabled, |this| this.cursor_pointer())
            .child(knob)
            .when_some(self.on_click.filter(|_| !self.disabled), |this, handler| {
                this.on_click(move |_, window, cx| handler(&!checked, window, cx))
            })
    }
}
