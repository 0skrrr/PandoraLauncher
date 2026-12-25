//! Settings › Appearance › Theme from the design system: one card per theme file, each with a
//! small preview drawn in that theme's own colours, font and corners. Clicking a card uses it;
//! the theme in use has a `text` outline and says "In use".

use std::rc::Rc;

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::{
    component::pixel::{Frame, FrameColors, display_font, parse_color_text, token_color},
    interface_config::{DEFAULT_FONT, InterfaceConfig},
    settings::SettingItemWidget,
    theme_file::{FileThemes, ThemeExtras},
};

const CARD_WIDTH: f32 = 240.0;

pub(super) fn widget() -> SettingItemWidget {
    SettingItemWidget::Any(Rc::new(|_, cx| {
        let active = cx.theme().theme_name().clone();
        let mut themes: Vec<(SharedString, ThemeExtras)> = FileThemes::get(cx)
            .themes
            .iter()
            .map(|(name, theme)| (name.clone(), theme.extras.clone()))
            .collect();
        // Pandora's own themes first, then its clean ones, Dark before Light; then the rest by name.
        themes.sort_by_key(|(name, _)| {
            (!name.starts_with("Pandora"), name.contains("Clean"), name.contains("Light"), name.clone())
        });

        // Two to a row, so the dark and light version of a theme are side by side.
        // Wider than the label column, so the settings row puts the cards under the title.
        let mut cards = themes
            .into_iter()
            .enumerate()
            .map(|(index, (name, extras))| card(index, name.clone(), &extras, name == active, cx))
            .collect::<Vec<_>>()
            .into_iter();
        let mut rows = v_flex().gap_3();
        while cards.len() > 0 {
            rows = rows.child(h_flex().gap_3().children(cards.by_ref().take(2)));
        }
        rows.into_any_element()
    }))
}

fn card(index: usize, name: SharedString, extras: &ThemeExtras, in_use: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let text = token_color("text", cx).unwrap_or(theme.foreground);
    let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
    let border = token_color("border", cx).unwrap_or(theme.border);
    let group: SharedString = format!("theme-card-{index}").into();

    let content = v_flex().w(px(CARD_WIDTH)).p(px(10.0)).gap(px(10.0)).child(preview(extras)).child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .line_height(px(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(text)
                    .child(name.clone()),
            )
            .when(in_use, |this| {
                this.child(
                    div()
                        .font_family(display_font(cx))
                        .text_size(px(12.0))
                        .text_color(muted)
                        .child(t::shell::in_use()),
                )
            }),
    );

    let frame = Frame::new(FrameColors {
        fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
        border: Some(if in_use { text } else { border }),
        bevel_top: token_color("bevel-light", cx),
        bevel_bottom: None,
    })
    .hover(FrameColors {
        border: Some(token_color("border-strong", cx).unwrap_or(border)),
        ..Default::default()
    })
    .large();

    frame
        .render(group.clone(), content, cx)
        .id(("theme-card", index))
        .group(group)
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            InterfaceConfig::get_mut(cx).set_active_theme(name.clone());
            InterfaceConfig::apply_theme(cx, true);
        })
}

/// A Play button, a secondary button and a toggle, in the card's theme rather than the one in use.
fn preview(extras: &ThemeExtras) -> Div {
    let color = |key: &str, fallback: u32| {
        extras
            .token(key)
            .and_then(|v| parse_color_text(v.trim()))
            .unwrap_or_else(|| rgb(fallback).into())
    };
    let bg = color("bg", 0x101010);
    let elevated = color("bg-elevated", 0x1c1c1c);
    let border = color("border-strong", 0x444444);
    let accent = color("accent", 0xf0f0f0);
    let accent_text = color("accent-text", 0x101010);
    let text = color("text", 0xf0f0f0);
    let radius = px(extras
        .token("radius")
        .and_then(|v| v.trim().trim_end_matches("px").parse().ok())
        .unwrap_or(0.0));
    let font = extras.font_display.clone().unwrap_or(SharedString::new_static(DEFAULT_FONT));

    let pill = |fill: Hsla, fg: Hsla, label: &'static str| {
        div()
            .px(px(10.0))
            .h(px(24.0))
            .flex()
            .items_center()
            .bg(fill)
            .text_color(fg)
            .rounded(radius)
            .font_family(font.clone())
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .child(label)
    };

    h_flex()
        .h(px(64.0))
        .px(px(10.0))
        .gap(px(6.0))
        .bg(bg)
        .rounded(radius)
        .child(pill(accent, accent_text, "Play"))
        .child(pill(elevated, text, "Cancel").border_1().border_color(border))
        .child(div().flex_1())
        .child(
            div()
                .w(px(30.0))
                .h(px(18.0))
                .p(px(2.0))
                .flex()
                .justify_end()
                .bg(accent)
                .when(radius > px(0.0), |this| this.rounded_full())
                .child(div().size(px(14.0)).bg(accent_text).when(radius > px(0.0), |this| this.rounded_full())),
        )
}
