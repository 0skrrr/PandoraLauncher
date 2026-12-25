//! Home from the design system. It answers one question: what do you want to play? One big
//! Play for the instance you played last, then up to four recent ones, then Quickplay for a
//! ready-made pack without making an instance. No news feed, no stats.

use bridge::instance::InstanceStatus;
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme as _, Icon, h_flex,
    menu::{ContextMenuExt, PopupMenu},
    v_flex,
};

use crate::{
    component::{
        pixel::{Frame, FrameColors, display_font, is_pixel, keyboard_focus, token_color, token_px},
        pixel_button::PxButton,
    },
    entity::{
        DataEntities,
        instance::{
            InstanceAddedEvent, InstanceEntry, InstanceModifiedEvent, InstanceMovedToTopEvent, InstanceRemovedEvent,
        },
    },
    icon::PandoraIcon,
    pages::page::Page,
    png_render_cache, root,
    ui::PageType,
};

const RECENT_COUNT: usize = 4;

pub struct HomePage {
    data: DataEntities,
    _subscriptions: Vec<Subscription>,
}

impl HomePage {
    pub fn new(data: &DataEntities, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let instances = &data.instances;
        let subscriptions = vec![
            cx.subscribe(instances, |_, _, _: &InstanceAddedEvent, cx| cx.notify()),
            cx.subscribe(instances, |_, _, _: &InstanceModifiedEvent, cx| cx.notify()),
            cx.subscribe(instances, |_, _, _: &InstanceRemovedEvent, cx| cx.notify()),
            cx.subscribe(instances, |_, _, _: &InstanceMovedToTopEvent, cx| cx.notify()),
        ];
        Self {
            data: data.clone(),
            _subscriptions: subscriptions,
        }
    }
}

impl Page for HomePage {
    fn controls(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _cx: &App) -> bool {
        true
    }
}

pub(crate) fn art(entry: &InstanceEntry, size: u32, cx: &mut App) -> AnyElement {
    let size_px = px(size as f32);
    if let Some(icon) = entry.icon.clone() {
        let transform = png_render_cache::ImageTransformation::Resize {
            width: size,
            height: size,
        };
        return png_render_cache::render_with_transform(icon, transform, cx)
            .size(size_px)
            .flex_none()
            .into_any_element();
    }
    let icon_path = entry.configuration.instance_fallback_icon.map(|s| s.as_str()).unwrap_or("icons/box.svg");
    div()
        .size(size_px)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .bg(token_color("bg-active", cx).unwrap_or(cx.theme().muted))
        .text_color(token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground))
        .when(!is_pixel(cx), |this| this.rounded(cx.theme().radius))
        .child(Icon::default().path(crate::icon::themed_icon_path(icon_path)).size(size_px * 0.55))
        .into_any_element()
}

pub(crate) fn card_frame(cx: &App) -> Frame {
    let theme = cx.theme();
    let border = token_color("border", cx).unwrap_or(theme.border);
    Frame::new(FrameColors {
        fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
        border: Some(border),
        bevel_top: token_color("bevel-light", cx),
        bevel_bottom: None,
    })
    .hover(FrameColors {
        border: Some(token_color("border-strong", cx).unwrap_or(border)),
        ..Default::default()
    })
    .large()
}

pub(crate) fn loader_and_version(entry: &InstanceEntry) -> String {
    format!(
        "{} {}",
        entry.configuration.loader.pretty_name(),
        entry.configuration.minecraft_version.as_str()
    )
}

pub(crate) fn open_instance(name: SharedString) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        root::switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx)
    }
}

fn instance_menu(
    entry: &InstanceEntry,
    data: &DataEntities,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let (instance, data) = (entry.clone(), data.clone());
    move |menu, _, cx| crate::instance_menu::build(menu, &instance, &data, cx)
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries: Vec<InstanceEntry> = self
            .data
            .instances
            .read(cx)
            .entries
            .values()
            .map(|entry| entry.read(cx).clone())
            .filter(|entry| entry.name != schema::quickplay::INSTANCE_NAME)
            .take(RECENT_COUNT + 1)
            .collect();

        let theme = cx.theme();
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let faint = token_color("text-faint", cx).unwrap_or(theme.muted_foreground);
        let space_4 = token_px("space-4", 16.0, cx);
        let display = display_font(cx);
        let heading = |label: &'static str| {
            div()
                .font_family(display.clone())
                .text_size(px(18.0))
                .line_height(px(22.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(text)
                .child(label)
        };

        let mut page = v_flex()
            .px(token_px("space-6", 32.0, cx))
            .py(token_px("space-5", 24.0, cx))
            .gap(token_px("space-5", 24.0, cx))
            .max_w(px(1040.0));

        if let Some(last) = entries.first() {
            let id = last.id;
            let name = last.name.clone();
            let data = self.data.clone();
            let play = match last.status {
                InstanceStatus::NotRunning => PxButton::new("home-play")
                    .primary()
                    .large()
                    .icon(PandoraIcon::Play)
                    .label(t::shell::play())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        root::start_instance(id, name.clone(), None, &data, window, cx);
                    }),
                InstanceStatus::Launching => PxButton::new("home-play")
                    .large()
                    .icon(PandoraIcon::Loader)
                    .label(t::instance::start::starting())
                    .disabled(true),
                InstanceStatus::Running | InstanceStatus::Stopping => {
                    let backend_handle = data.backend_handle.clone();
                    PxButton::new("home-play")
                        .danger()
                        .large()
                        .icon(PandoraIcon::Close)
                        .label(t::shell::stop())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            backend_handle.send(bridge::message::MessageToBackend::KillInstance { id });
                        })
                },
            };

            let content = h_flex()
                .p(px(20.0))
                .gap(space_4)
                .child(art(last, 56, cx))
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
                                .child(last.name.clone()),
                        )
                        .child(div().text_color(faint).truncate().child(loader_and_version(last))),
                )
                .child(play);

            let card = card_frame(cx).render("home-last", content, cx).id("home-last");
            page = page.child(heading(t::shell::jump_back_in())).child(
                keyboard_focus(card, "home-last".into(), window, cx)
                    .group("home-last")
                    .cursor_pointer()
                    .on_click(open_instance(last.name.clone()))
                    .context_menu(instance_menu(last, &self.data)),
            );
        } else {
            let create = PxButton::new("home-create")
                .primary()
                .large()
                .icon(PandoraIcon::Plus)
                .label(t::instance::create())
                .on_click({
                    let data = self.data.clone();
                    move |_, window, cx| {
                        crate::modals::create_instance::open_create_instance(
                            data.metadata.clone(),
                            data.instances.clone(),
                            data.backend_handle.clone(),
                            window,
                            cx,
                        )
                    }
                });
            page = page.child(
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(heading(t::shell::no_instances()))
                    .child(div().text_color(muted).child(t::shell::no_instances_desc()))
                    .child(div().pt_2().child(create)),
            );
        }

        if entries.len() > 1 {
            let mut row = h_flex().gap(space_4).items_stretch();
            for (index, entry) in entries.iter().skip(1).enumerate() {
                let group: SharedString = format!("home-recent-{index}").into();
                let content = v_flex().p(space_4).gap(px(10.0)).child(art(entry, 56, cx)).child(
                    v_flex()
                        .child(
                            div()
                                .text_color(text)
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(entry.name.clone()),
                        )
                        .child(div().text_sm().text_color(faint).truncate().child(loader_and_version(entry))),
                );
                let card = card_frame(cx).render(group.clone(), content, cx).id(group.clone());
                row = row.child(
                    div().flex_1().min_w_0().child(
                        keyboard_focus(card, group.clone().into(), window, cx)
                            .group(group)
                            .cursor_pointer()
                            .on_click(open_instance(entry.name.clone()))
                            .context_menu(instance_menu(entry, &self.data)),
                    ),
                );
            }
            for _ in entries.len() - 1..RECENT_COUNT {
                row = row.child(div().flex_1());
            }

            let all = PxButton::new("home-all-instances")
                .label(t::shell::all_instances())
                .on_click(|_, window, cx| root::switch_page(PageType::Instances, &[], window, cx));
            page = page
                .child(h_flex().child(div().flex_1().child(heading(t::shell::recent()))).child(all))
                .child(row);
        }

        // Quickplay: one quiet row, so a fresh pack is one click away without being the page.
        let quickplay = keyboard_focus(h_flex().id("home-quickplay"), "home-quickplay".into(), window, cx)
            .gap(token_px("space-3", 12.0, cx))
            .py_2()
            .cursor_pointer()
            .child(
                Icon::new(PandoraIcon::Rocket)
                    .size(if is_pixel(cx) { px(24.0) } else { px(16.0) })
                    .text_color(muted),
            )
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_color(text).font_weight(FontWeight::SEMIBOLD).child(t::quickplay::title()))
                    .child(div().text_sm().text_color(muted).child(t::shell::quickplay_desc())),
            )
            .child(Icon::new(PandoraIcon::ChevronRight).text_color(faint))
            .on_click(|_, window, cx| root::switch_page(PageType::Quickplay, &[PageType::Home], window, cx));

        page.child(quickplay)
    }
}
