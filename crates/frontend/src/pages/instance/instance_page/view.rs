//! The instance page from the design system: a header with the instance's picture, name and
//! one line of facts, one Play button and a ••• menu, then four tabs (Content, Worlds, Logs,
//! Settings). The old subpages stay as they are and are shown under the tabs: Mods, Resource
//! packs and Shaders become one Content tab with a segmented control, Quickplay becomes Worlds,
//! and the live game output joins Logs.
//!
//! In its own file so `instance_page.rs` only needs two small hooks.

use bridge::{
    instance::{ContentFolder, InstanceStatus},
    message::MessageToBackend,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme as _, Icon,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};

use super::{InstancePage, InstanceSubpageType};
use crate::{
    component::{
        pixel::{display_font, is_pixel, token_color, token_px},
        pixel_button::PxButton,
        pixel_tabs::{PxSegmented, PxTabs},
    },
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    png_render_cache, root,
};

/// The title bar no longer carries the instance's buttons; they are in the header.
pub(super) const REDESIGNED: bool = true;

const CONTENT: usize = 0;
const WORLDS: usize = 1;
const LOGS: usize = 2;
const SETTINGS: usize = 3;

fn tab_of(page: InstanceSubpageType) -> usize {
    match page {
        InstanceSubpageType::Mods
        | InstanceSubpageType::ResourcePacks
        | InstanceSubpageType::Shaders
        | InstanceSubpageType::Screenshots
        | InstanceSubpageType::Files => CONTENT,
        InstanceSubpageType::Quickplay => WORLDS,
        InstanceSubpageType::Logs | InstanceSubpageType::LiveGameOutput => LOGS,
        InstanceSubpageType::Settings => SETTINGS,
    }
}

fn set_subpage(page: InstanceSubpageType, cx: &mut App) {
    InterfaceConfig::get_mut(cx).instance_subpage = page;
    cx.refresh_windows();
}

fn format_playtime(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    if hours > 0 {
        format!("{hours}{} {minutes}{}", t::time::h(), t::time::m())
    } else {
        format!("{minutes}{}", t::time::m())
    }
}

impl InstancePage {
    /// The whole page. Always `Some`; the `Option` keeps the hook in `render` to one `if let`.
    pub(super) fn render_redesigned(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page_type = self.subpage.page_type();
        let entry = self.instance.read(cx).clone();
        let show_shaders = entry.configuration.show_shader_tab || page_type == InstanceSubpageType::Shaders;
        let has_live_output = entry.live_game_output.is_some();

        let tabs = PxTabs::new("instance-tabs")
            .tab(t::shell::content())
            .tab(t::instance::worlds())
            .tab(t::instance::logs::title())
            .tab(t::settings::title())
            .selected(tab_of(page_type))
            .on_select(move |index, _, cx| {
                let current = InterfaceConfig::get(cx).instance_subpage;
                if tab_of(current) == index {
                    return;
                }
                let page = match index {
                    CONTENT => InstanceSubpageType::Mods,
                    WORLDS => InstanceSubpageType::Quickplay,
                    LOGS if has_live_output => InstanceSubpageType::LiveGameOutput,
                    LOGS => InstanceSubpageType::Logs,
                    _ => InstanceSubpageType::Settings,
                };
                set_subpage(page, cx);
            });

        // A second row under the tabs, only where a tab has more than one view.
        let views = match tab_of(page_type) {
            CONTENT => {
                let count = |folder: ContentFolder| {
                    entry.content[folder]
                        .read(cx)
                        .as_ref()
                        .map(|items| items.iter().filter(|item| !item.other_version).count())
                };
                let mut pages = vec![
                    (t::instance::content::mods(), count(ContentFolder::Mods), InstanceSubpageType::Mods),
                    (
                        t::instance::content::resourcepacks(),
                        count(ContentFolder::ResourcePacks),
                        InstanceSubpageType::ResourcePacks,
                    ),
                ];
                if show_shaders {
                    pages.push((
                        t::instance::content::shaders(),
                        count(ContentFolder::Shaders),
                        InstanceSubpageType::Shaders,
                    ));
                }
                pages.push((
                    t::instance::screenshots(),
                    entry.screenshots.read(cx).as_ref().map(|items| items.len()),
                    InstanceSubpageType::Screenshots,
                ));
                pages.push((t::files::title(), None, InstanceSubpageType::Files));
                Some(Self::segmented("content-views", pages, page_type))
            },
            LOGS if has_live_output => Some(Self::segmented(
                "log-views",
                vec![
                    (t::shell::live(), None, InstanceSubpageType::LiveGameOutput),
                    (t::shell::past_logs(), None, InstanceSubpageType::Logs),
                ],
                page_type,
            )),
            _ => None,
        };

        let space_6 = token_px("space-6", 32.0, cx);
        let header = self.render_header(cx);
        Some(
            v_flex()
                .size_full()
                .child(
                    v_flex()
                        .px(space_6)
                        .pt(token_px("space-5", 24.0, cx))
                        .gap(token_px("space-4", 16.0, cx))
                        .child(header)
                        .children(crate::modals::find_broken_mod::notice(&entry, &self.data, cx))
                        .child(tabs)
                        .when_some(views, |this, views| this.child(h_flex().pb_1().child(views))),
                )
                // The old subpages pad themselves by 16px; this lines them up with the header.
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px(space_6 - px(16.0))
                        .pb(px(16.0))
                        .child(self.subpage.clone().into_any_element()),
                )
                .into_any_element(),
        )
    }

    fn segmented(
        id: &'static str,
        pages: Vec<(&'static str, Option<usize>, InstanceSubpageType)>,
        current: InstanceSubpageType,
    ) -> PxSegmented {
        let selected = pages.iter().position(|(_, _, page)| *page == current).unwrap_or(0);
        let targets: Vec<InstanceSubpageType> = pages.iter().map(|(_, _, page)| *page).collect();
        let mut control = PxSegmented::new(id).selected(selected);
        for (label, count, _) in pages {
            control = control.item(label, count);
        }
        control.on_select(move |index, _, cx| {
            if let Some(page) = targets.get(index) {
                set_subpage(*page, cx);
            }
        })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let entry = self.instance.read(cx).clone();
        let id = entry.id;
        let name = entry.name.clone();
        let data = self.data.clone();
        let theme = cx.theme();
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let faint = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);

        let art_size = px(56.0);
        let art = if let Some(icon) = entry.icon.clone() {
            let transform = png_render_cache::ImageTransformation::Resize { width: 56, height: 56 };
            png_render_cache::render_with_transform(icon, transform, cx)
                .size(art_size)
                .into_any_element()
        } else {
            let icon_path = entry.configuration.instance_fallback_icon.map(|s| s.as_str()).unwrap_or("icons/box.svg");
            div()
                .size(art_size)
                .flex()
                .items_center()
                .justify_center()
                .bg(token_color("bg-active", cx).unwrap_or(theme.muted))
                .text_color(token_color("text-muted", cx).unwrap_or(theme.muted_foreground))
                .when(!is_pixel(cx), |this| this.rounded(theme.radius))
                .child(Icon::default().path(crate::icon::themed_icon_path(icon_path)).size(px(32.0)))
                .into_any_element()
        };

        let mut facts = vec![format!(
            "{} {}",
            entry.configuration.loader.pretty_name(),
            entry.configuration.minecraft_version.as_str()
        )];
        if let Some(mods) = entry.content[ContentFolder::Mods].read(cx).as_ref()
            && !mods.is_empty()
        {
            facts.push(t::shell::mods_count(mods.iter().filter(|item| !item.other_version).count()).to_string());
        }
        facts.push(if entry.playtime.total_secs > 0 {
            t::shell::played(&format_playtime(entry.playtime.total_secs)).to_string()
        } else {
            t::shell::not_played().to_string()
        });

        let play = match entry.status {
            InstanceStatus::NotRunning => PxButton::new("play")
                .primary()
                .large()
                .icon(PandoraIcon::Play)
                .label(t::shell::play())
                .on_click({
                    let (name, data) = (name.clone(), data.clone());
                    move |_, window, cx| root::start_instance(id, name.clone(), None, &data, window, cx)
                }),
            InstanceStatus::Launching => PxButton::new("play")
                .large()
                .icon(PandoraIcon::Loader)
                .label(t::instance::start::starting())
                .disabled(true),
            InstanceStatus::Running | InstanceStatus::Stopping => PxButton::new("play")
                .danger()
                .large()
                .icon(PandoraIcon::Close)
                .label(if entry.status == InstanceStatus::Stopping {
                    t::instance::start::stopping()
                } else {
                    t::shell::stop()
                })
                .on_click({
                    let backend_handle = data.backend_handle.clone();
                    move |_, _, _| backend_handle.send(MessageToBackend::KillInstance { id })
                }),
        };

        let running = entry.status == InstanceStatus::Running;
        let dot_minecraft = entry.dot_minecraft_folder.clone();
        let more = Button::new("instance-more")
            .ghost()
            .icon(PandoraIcon::Ellipsis)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let dot_minecraft = dot_minecraft.clone();
                let menu = menu
                    .item(PopupMenuItem::new(t::instance::open_folder()).on_click(move |_, window, cx| {
                        crate::open_folder(&dot_minecraft, window, cx);
                    }))
                    .item(PopupMenuItem::new(t::mod_search::title()).on_click({
                        let data = data.clone();
                        move |_, window, cx| crate::modals::find_broken_mod::open(id, data.clone(), window, cx)
                    }))
                    .when_some(crate::undo_update::menu_item(id, &data, cx), |menu, item| menu.item(item));
                if running {
                    let (name, data) = (name.clone(), data.clone());
                    menu.item(PopupMenuItem::new(t::shell::start_another()).on_click(move |_, window, cx| {
                        crate::modals::second_copy::open(id, name.clone(), data.clone(), window, cx);
                    }))
                } else {
                    menu
                }
            });

        h_flex()
            .gap(token_px("space-4", 16.0, cx))
            .child(art)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_family(display_font(cx))
                            .text_size(px(26.0))
                            .line_height(px(30.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text)
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .child(div().text_color(faint).truncate().child(facts.join(" · "))),
            )
            .child(more)
            .child(play)
            .into_any_element()
    }
}
