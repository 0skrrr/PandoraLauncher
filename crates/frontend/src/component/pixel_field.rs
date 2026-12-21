//! Text fields, number fields and dropdowns in the theme's pixel frame.
//!
//! The widgets come from gpui-component and stay unchanged: in pixel themes they are drawn
//! without their own border and background, inside a sunken [`Frame`]. Other themes keep
//! the widget as it is.

use gpui::*;
use gpui_component::{
    input::{Input, NumberInput},
    searchable_list::{SearchableListDelegate, SearchableListItem},
    select::Select,
    ActiveTheme,
};

use crate::component::pixel::{is_pixel, token_color, Frame, FrameColors};

/// A gpui-component widget that can drop its own border and background.
pub trait PixelField: IntoElement + Styled + Sized + 'static {
    fn plain(self) -> Self;

    /// Draws the widget in a sunken pixel frame in pixel themes, and unchanged otherwise.
    /// Its width, flex and margins move to the frame, so the layout stays the same.
    fn pixel_field(mut self, cx: &App) -> AnyElement {
        if !is_pixel(cx) {
            return self.into_any_element();
        }
        let mut outer = div().flex().items_center().group("px-field");
        {
            let inner = self.style();
            let wrap = outer.style();
            // The widgets fill their parent's width unless told otherwise.
            wrap.size.width = Some(inner.size.width.take().unwrap_or(relative(1.).into()));
            wrap.min_size.width = inner.min_size.width.take();
            wrap.max_size.width = inner.max_size.width.take();
            wrap.flex_grow = inner.flex_grow.take();
            wrap.flex_shrink = inner.flex_shrink.take();
            wrap.flex_basis = inner.flex_basis.take();
            wrap.margin = std::mem::take(&mut inner.margin);
        }
        // A caller's border colour, such as red for an invalid name, colours the frame.
        let caller_border = self.style().border_color.take();
        let theme = cx.theme();
        let sunken = token_color("bg-sunken", cx).unwrap_or(theme.background);
        let border = caller_border.unwrap_or_else(|| token_color("border-strong", cx).unwrap_or(theme.input));
        let hover = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);
        let frame = Frame::new(FrameColors {
            fill: Some(sunken),
            border: Some(border),
            bevel_top: token_color("bevel-dark", cx),
            bevel_bottom: None,
        })
        .hover(FrameColors { border: Some(hover), ..Default::default() });
        frame.decorate("px-field", outer, cx).child(self.plain().w_full()).into_any_element()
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

