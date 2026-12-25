//! Dialogs in the theme's look. gpui-component draws the dialog itself; this sets its title
//! in the display font. In pixel themes dialogs, menus, dropdown lists and toasts all get a frame's
//! notched border and hard shadow, through the small patch in `patches/gpui-component-pixel-surface.patch`.

use gpui::*;
use gpui_component::{ActiveTheme, PixelSurface, dialog::Dialog, input::InputState, set_pixel_surface};

use crate::component::pixel::{display_font, is_pixel, token_color, token_px, token_shadow};

pub trait PixelDialog: Sized {
    /// Sets the dialog's title in the display font, and styles the dialog for the theme.
    fn pixel_title(self, title: impl IntoElement, cx: &App) -> Self;

    /// Enter in `input` does what the main button does. Goes after [`Self::pixel_title`].
    fn submit_on_enter(self, input: &Entity<InputState>, submit: impl Fn(&mut Window, &mut App) + 'static) -> Self;
}

impl PixelDialog for Dialog {
    fn pixel_title(self, title: impl IntoElement, cx: &App) -> Self {
        let heading = div()
            .font_family(display_font(cx))
            .text_size(px(18.0))
            .line_height(px(22.0))
            .font_weight(FontWeight::MEDIUM)
            .child(title);
        // Enter would close the dialog. Now it only presses the button that has the focus.
        let dialog = self.title(heading).on_ok(|_, _, cx| {
            cx.propagate();
            false
        });
        if !is_pixel(cx) {
            return dialog;
        }
        let theme = cx.theme();
        // The notched border comes from the pixel surface set in [`apply_pixel_surface`].
        dialog.border_0().bg(token_color("bg-elevated", cx).unwrap_or(theme.background))
    }

    fn submit_on_enter(self, input: &Entity<InputState>, submit: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        let input = input.clone();
        self.on_ok(move |_, window, cx| {
            if input.focus_handle(cx).is_focused(window) {
                submit(window, cx);
            } else {
                cx.propagate();
            }
            false
        })
    }
}

/// Hands the active theme's popup edge to gpui-component. Call it after every theme change.
pub fn apply_pixel_surface(cx: &App) {
    let (offset, shadow) =
        token_shadow("shadow-md", cx).map_or((px(0.0), transparent_black()), |(x, _, _, color)| (px(x), color));
    set_pixel_surface(is_pixel(cx).then(|| PixelSurface {
        step: token_px("pixel-step", 2.0, cx),
        border: token_color("border-strong", cx).unwrap_or(cx.theme().border),
        shadow,
        shadow_offset: offset,
    }));
}
