//! Text fields, number fields and dropdowns in the theme's pixel frame.
//!
//! The widgets come from gpui-component and stay unchanged: in pixel themes they are drawn
//! without their own border and background, inside a sunken [`Frame`]. Other themes keep
//! the look of the widget.

use gpui::*;
use gpui_component::{
    ActiveTheme,
    input::{Input, NumberInput, Textarea},
    searchable_list::{SearchableListDelegate, SearchableListItem},
    select::Select,
};

use crate::component::pixel::{Frame, FrameColors, is_pixel, move_layout, token_color};

/// A gpui-component widget that can drop its own border and background.
pub trait PixelField: IntoElement + Styled + Sized + 'static {
    fn plain(self) -> Self;

    /// Draws the widget in a sunken pixel frame in pixel themes, and with its own look otherwise.
    /// Its width, flex and margins move to a box around it, so the layout is the same in every theme.
    #[track_caller]
    fn pixel_field(mut self, cx: &App) -> AnyElement {
        let mut outer = div().flex().items_center().group("px-field");
        move_layout(self.style(), outer.style());
        // The widgets fill their parent's width unless told otherwise.
        outer.style().size.width.get_or_insert(relative(1.).into());
        if !is_pixel(cx) {
            return outer.child(self.w_full()).into_any_element();
        }
        // A caller's border colour, such as red for an invalid name, colours the frame.
        let border = self.style().border_color.take();
        FieldFrame {
            id: ElementId::CodeLocation(*std::panic::Location::caller()),
            outer,
            border,
            widget: self.plain().w_full().into_any_element(),
        }
        .into_any_element()
    }
}

/// The frame around a field. Its border takes the focus colour while the field has focus.
#[derive(IntoElement)]
struct FieldFrame {
    id: ElementId,
    outer: Div,
    border: Option<Hsla>,
    widget: AnyElement,
}

impl RenderOnce for FieldFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Never focused itself: it only tells whether the widget inside is.
        let handle = window
            .use_keyed_state(self.id, cx, |_, cx| cx.focus_handle().tab_stop(false))
            .read(cx)
            .clone();
        let focused = handle.contains_focused(window, cx);

        let theme = cx.theme();
        let border = if focused {
            token_color("focus", cx).unwrap_or(theme.ring)
        } else {
            self.border.unwrap_or_else(|| token_color("border-strong", cx).unwrap_or(theme.input))
        };
        let mut frame = Frame::new(FrameColors {
            fill: Some(token_color("bg-sunken", cx).unwrap_or(theme.background)),
            border: Some(border),
            bevel_top: token_color("bevel-dark", cx),
            bevel_bottom: None,
        });
        if !focused && self.border.is_none() {
            let hover = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);
            frame = frame.hover(FrameColors {
                border: Some(hover),
                ..Default::default()
            });
        }
        frame.decorate("px-field", self.outer, cx).track_focus(&handle).child(self.widget)
    }
}

impl PixelField for Input {
    fn plain(self) -> Self {
        self.appearance(false)
    }
}

impl PixelField for NumberInput {
    fn plain(self) -> Self {
        self.appearance(false)
    }
}

impl<D> PixelField for Select<D>
where
    D: SearchableListDelegate + 'static,
    <D::Item as SearchableListItem>::Value: PartialEq + Clone,
{
    fn plain(self) -> Self {
        self.appearance(false)
    }
}

impl PixelField for Textarea {
    fn plain(self) -> Self {
        self.appearance(false)
    }
}
