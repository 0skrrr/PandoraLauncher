//! The design system's Tabs and SegmentedControl.
//!
//! Tabs switch between the parts of one page (an instance has Content, Worlds, Logs and
//! Settings). A segmented control picks a view inside one part (Mods, Resource packs,
//! Shaders). Both use the display font and follow the theme's corners.

use std::rc::Rc;

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme as _, h_flex};

use crate::component::pixel::{Frame, FrameColors, display_font, is_pixel, keyboard_focus, token_color, token_px};

type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App) + 'static>;

/// A row of tabs with a line under it. The selected tab has a thick `accent` underline.
#[derive(IntoElement)]
pub struct PxTabs {
    id: ElementId,
    labels: Vec<SharedString>,
    selected: usize,
    on_select: Option<SelectHandler>,
}

impl PxTabs {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            labels: Vec::new(),
            selected: 0,
            on_select: None,
        }
    }

    pub fn tab(mut self, label: impl Into<SharedString>) -> Self {
        self.labels.push(label.into());
        self
    }

    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for PxTabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let accent = token_color("accent", cx).unwrap_or(theme.primary);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let underline = if is_pixel(cx) { px(3.0) } else { px(2.0) };

        let mut row = h_flex()
            .id(self.id)
            .gap(token_px("space-5", 24.0, cx))
            .border_b(border_width)
            .border_color(border)
            .font_family(display_font(cx))
            .text_size(px(15.0))
            .font_weight(FontWeight::MEDIUM);

        for (index, label) in self.labels.into_iter().enumerate() {
            let selected = index == self.selected;
            let on_select = self.on_select.clone();
            row = row.child(
                keyboard_focus(div().id(index), index.into(), window, cx)
                    .role(Role::Tab)
                    .aria_selected(selected)
                    .pt(px(8.0))
                    .pb(px(10.0) - underline)
                    .mb(-border_width)
                    .border_b(underline)
                    .border_color(if selected { accent } else { transparent_black() })
                    .text_color(if selected { text } else { muted })
                    .when(!selected, |this| this.hover(move |this| this.text_color(text)))
                    .cursor_pointer()
                    .child(label)
                    .when_some(on_select, |this, handler| {
                        this.on_click(move |_, window, cx| handler(index, window, cx))
                    }),
            );
        }
        row
    }
}

/// A small group of buttons where exactly one is pressed, each with an optional count.
#[derive(IntoElement)]
pub struct PxSegmented {
    id: ElementId,
    items: Vec<(SharedString, Option<usize>)>,
    selected: usize,
    on_select: Option<SelectHandler>,
}

impl PxSegmented {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            items: Vec::new(),
            selected: 0,
            on_select: None,
        }
    }

    pub fn item(mut self, label: impl Into<SharedString>, count: Option<usize>) -> Self {
        self.items.push((label.into(), count));
        self
    }

    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for PxSegmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let faint = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);
        let active = token_color("bg-active", cx).unwrap_or(theme.secondary_active);
        let hover = token_color("bg-hover", cx).unwrap_or(theme.secondary_hover);
        let outer = Frame::new(FrameColors {
            fill: Some(token_color("bg-sunken", cx).unwrap_or(theme.background)),
            border: Some(token_color("border", cx).unwrap_or(theme.border)),
            ..Default::default()
        });
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);

        let mut buttons = h_flex().gap(px(2.0)).p(px(2.0) + border_width);
        for (index, (label, count)) in self.items.into_iter().enumerate() {
            let selected = index == self.selected;
            let group: SharedString = format!("seg-{:?}-{index}", self.id).into();
            let content = h_flex()
                .h(px(26.0))
                .px(px(10.0))
                .gap(px(6.0))
                .text_color(if selected { text } else { muted })
                .child(label)
                .when_some(count, |this, count| {
                    this.child(div().text_color(faint).font_weight(FontWeight::NORMAL).child(count.to_string()))
                });
            let frame = if selected {
                Frame::new(FrameColors {
                    fill: Some(active),
                    ..Default::default()
                })
            } else {
                Frame::new(FrameColors {
                    fill: Some(transparent_black()),
                    ..Default::default()
                })
                .hover(FrameColors {
                    fill: Some(hover),
                    ..Default::default()
                })
            };
            let on_select = self.on_select.clone();
            buttons = buttons.child(
                keyboard_focus(
                    frame.render(group.clone(), content, cx).id(group.clone()),
                    group.clone().into(),
                    window,
                    cx,
                )
                .role(Role::RadioButton)
                .aria_selected(selected)
                .group(group)
                .cursor_pointer()
                .when_some(on_select, |this, handler| this.on_click(move |_, window, cx| handler(index, window, cx))),
            );
        }

        outer
            .render(self.id.to_string(), buttons, cx)
            .flex_none()
            .font_family(display_font(cx))
            .text_size(px(15.0))
            .font_weight(FontWeight::MEDIUM)
    }
}
