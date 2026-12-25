//! Library: the place for everything that isn't one instance. It links to Screenshots, Import,
//! Syncing, Skins and Bedrock, which keep their own pages.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme as _, Icon, h_flex, v_flex};

use crate::{
    component::pixel::{Frame, FrameColors, display_font, is_pixel, keyboard_focus, token_color, token_px},
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    pages::page::Page,
    ui::PageType,
};

pub struct LibraryPage;

impl LibraryPage {
    pub fn new(_data: &DataEntities, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self
    }
}

impl Page for LibraryPage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

impl Render for LibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut entries: Vec<(PandoraIcon, &'static str, &'static str, PageType)> = vec![
            (
                PandoraIcon::Image,
                t::screenshots::title(),
                t::screenshots::description(),
                PageType::Screenshots,
            ),
            (PandoraIcon::Download, t::import::label(), t::shell::import_desc(), PageType::Import),
            (
                PandoraIcon::RefreshCcw,
                t::instance::sync::label(),
                t::shell::sync_desc(),
                PageType::Syncing,
            ),
        ];
        if !InterfaceConfig::get(cx).hide_skins {
            entries.push((
                PandoraIcon::FaceSlightlySmiling,
                t::skins::title(),
                t::shell::skins_desc(),
                PageType::Skins,
            ));
            entries.push((PandoraIcon::User, t::skins_met::title(), t::skins_met::description(), PageType::SkinsMet));
        }

        // There's no Bedrock for Linux.
        if cfg!(any(windows, target_os = "macos")) {
            entries.push((PandoraIcon::Mountain, t::bedrock::title(), t::bedrock::description(), PageType::Bedrock));
        }

        let theme = cx.theme();
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let faint = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let hover = token_color("bg-hover", cx).unwrap_or(theme.list_hover);
        let art_bg = token_color("bg-active", cx).unwrap_or(theme.muted);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let icon_size = if is_pixel(cx) { px(24.0) } else { px(16.0) };

        let count = entries.len();
        let mut rows = v_flex();
        for (index, (icon, title, description, page)) in entries.into_iter().enumerate() {
            let group: SharedString = format!("library-row-{index}").into();
            rows = rows.child(
                keyboard_focus(h_flex().id(group.clone()), group.clone().into(), window, cx)
                    .group(group)
                    .gap(token_px("space-3", 12.0, cx))
                    .px(px(14.0))
                    .py(px(10.0))
                    .when(index + 1 < count, |this| this.border_b(border_width).border_color(border))
                    .hover(move |this| this.bg(hover))
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(32.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(art_bg)
                            .text_color(muted)
                            .when(!is_pixel(cx), |this| this.rounded(px(4.0)))
                            .child(Icon::new(icon).size(icon_size)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_color(text).font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_sm().text_color(muted).child(description)),
                    )
                    .child(Icon::new(PandoraIcon::ChevronRight).size(icon_size).text_color(faint))
                    .on_click(move |_, window, cx| {
                        crate::root::switch_page(page.clone(), &[PageType::Library], window, cx)
                    }),
            );
        }

        let list = Frame::new(FrameColors {
            fill: Some(token_color("bg-elevated", cx).unwrap_or(cx.theme().background)),
            border: Some(border),
            bevel_top: token_color("bevel-light", cx),
            bevel_bottom: None,
        })
        .large()
        .render("library-list", rows, cx);

        v_flex()
            .p(token_px("space-6", 32.0, cx))
            .gap(token_px("space-4", 16.0, cx))
            .max_w(px(720.0))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .font_family(display_font(cx))
                            .text_size(px(26.0))
                            .line_height(px(30.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text)
                            .child(t::shell::library()),
                    )
                    .child(div().text_color(muted).child(t::shell::library_desc())),
            )
            .child(list)
    }
}
