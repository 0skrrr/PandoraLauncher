//! Dialogs in the theme's look. gpui-component draws the dialog itself; this sets its title
//! in the display font and, in pixel themes, gives it the 2px strong border of a frame.

use gpui::*;
use gpui_component::{ActiveTheme, dialog::Dialog};

use crate::component::pixel::{display_font, is_pixel, token_color};

pub trait PixelDialog: Sized {
    /// Sets the dialog's title in the display font, and styles the dialog for the theme.
    fn pixel_title(self, title: impl IntoElement, cx: &App) -> Self;
}

impl PixelDialog for Dialog {
    fn pixel_title(self, title: impl IntoElement, cx: &App) -> Self {
        let heading = div().font_family(display_font(cx)).text_size(px(18.0)).line_height(px(22.0)).font_weight(FontWeight::MEDIUM).child(title);
        let dialog = self.title(heading);
        if !is_pixel(cx) {
            return dialog;
        }
        let theme = cx.theme();
        dialog
            .border_2()
            .border_color(token_color("border-strong", cx).unwrap_or(theme.border))
            .bg(token_color("bg-elevated", cx).unwrap_or(theme.background))
    }
}
