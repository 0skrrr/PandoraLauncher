//! The sidebar from the design system: the Pandora mark, four places (Home, Instances, Browse,
//! Library), pinned instances, and your account with the settings gear.
//!
//! It lives in its own file so that upstream changes to `ui.rs` merge cleanly: `ui.rs` only
//! calls [`LauncherUI::render_shell_sidebar`].

use bridge::instance::InstanceStatus;
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme as _, Icon, InteractiveElementExt, WindowExt, h_flex, menu::ContextMenuExt, scroll::ScrollableElement,
    tooltip::Tooltip, v_flex,
};

use super::{LauncherUI, PageType};
use crate::{
    component::{
        generic_title_bar::TitleBarState,
        pixel::{Frame, FrameColors, display_font, is_pixel, keyboard_focus, token_color, token_px},
        pixel_button::PxButton,
        shrinking_text::ShrinkingText,
    },
    entity::account::AccountExt,
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    png_render_cache,
};

/// Which of the four places a page belongs to, so its nav item shows as selected.
fn place_of(page: &PageType) -> Option<PageType> {
    Some(match page {
        PageType::Home | PageType::Quickplay => PageType::Home,
        PageType::Instances | PageType::InstancePage { .. } => PageType::Instances,
        PageType::Modrinth { .. } | PageType::Curseforge { .. } | PageType::ModrinthProject { .. } => {
            PageType::Modrinth { installing_for: None }
        },
        PageType::Library
        | PageType::Screenshots
        | PageType::SkinsMet
        | PageType::SkinEditor
        | PageType::Bedrock
        | PageType::BedrockBrowse
        | PageType::Import
        | PageType::Syncing
        | PageType::Skins => PageType::Library,
    })
}

/// One row of the sidebar: a nav place or a pinned instance.
fn nav_item(
    id: impl Into<ElementId>,
    icon: AnyElement,
    label: SharedString,
    selected: bool,
    iconized: bool,
    trailing: Option<AnyElement>,
    cx: &App,
) -> Stateful<Div> {
    let id: ElementId = id.into();
    let group: SharedString = format!("nav-{id:?}").into();
    let theme = cx.theme();
    let hover = token_color("bg-hover", cx).unwrap_or(theme.sidebar_accent);
    let active = token_color("bg-active", cx).unwrap_or(theme.sidebar_accent);
    let text = token_color("text", cx).unwrap_or(theme.sidebar_foreground);
    let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
    let height = token_px("control-h", 32.0, cx);
    let step = px(crate::theme_file::ThemeExtras::get(cx).pixel_step);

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

    let content = h_flex()
        .h(height)
        .gap(px(10.0))
        .when_else(iconized, |this| this.w(height).justify_center(), |this| this.w_full().px(px(10.0)))
        .font_family(display_font(cx))
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if selected { text } else { muted })
        .child(icon)
        .when(!iconized, |this| this.child(div().flex_1().min_w_0().truncate().child(label.clone())))
        .when_some(trailing.filter(|_| !iconized), |this, trailing| this.child(trailing));

    // The selected place also gets a bar in the text colour along its left edge, so selection
    // never depends on colour alone.
    let bar = selected.then(|| div().absolute().left_0().top(step).bottom(step).w(px(3.0)).bg(text));

    let mut frame = frame.render(group.clone(), content, cx);
    if !is_pixel(cx) {
        frame = frame.overflow_hidden();
    }
    frame
        .children(bar)
        .id(id)
        .group(group)
        .when(!iconized, |this| this.w_full())
        .cursor_pointer()
        .when(iconized, |this| {
            this.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        })
}

/// A nav icon: 24px pixel icons drawn 1:1, 16px line icons.
fn nav_icon(icon: PandoraIcon, color: Option<Hsla>, cx: &App) -> AnyElement {
    let size = if is_pixel(cx) { px(24.0) } else { px(16.0) };
    Icon::new(icon)
        .size(size)
        .when_some(color, |this, color| this.text_color(color))
        .into_any_element()
}

impl LauncherUI {
    /// Builds the whole sidebar. Always returns `Some`; the `Option` keeps the hook in `ui.rs`
    /// to one `if let` in front of the old sidebar code.
    pub(super) fn render_shell_sidebar(
        &mut self,
        page_type: &PageType,
        iconized: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let config = InterfaceConfig::get(cx);
        let show_icons = config.show_sidebar_icons || iconized;
        let selected_place = place_of(page_type);
        let accent = token_color("accent", cx).or(Some(cx.theme().sidebar_primary));

        let places: [(&'static str, PandoraIcon, PageType); 4] = [
            (t::shell::home(), PandoraIcon::House, PageType::Home),
            (t::instance::title(), PandoraIcon::Box, PageType::Instances),
            (t::shell::browse(), PandoraIcon::Compass, PageType::Modrinth { installing_for: None }),
            (t::shell::library(), PandoraIcon::Layers, PageType::Library),
        ];

        let mut nav = v_flex().gap(px(2.0)).when(iconized, |this| this.items_center());
        for (label, icon, page) in places {
            let selected = selected_place.as_ref() == Some(&page) && !self.is_pinned_page(page_type, cx);
            let icon = if show_icons {
                nav_icon(icon, selected.then_some(accent).flatten(), cx)
            } else {
                div().into_any_element()
            };
            let item = nav_item(label, icon, label.into(), selected, iconized, None, cx);
            nav = nav.child(keyboard_focus(item, label.into(), window, cx).on_click(cx.listener(
                move |launcher, _, window, cx| {
                    launcher.switch_page(page.clone(), &[], window, cx);
                },
            )));
        }

        let mut pinned = v_flex().gap(px(2.0)).when(iconized, |this| this.items_center());
        let mut instances = crate::instance_menu::pinned(&self.data, cx);
        let heading = if instances.is_empty() {
            t::shell::recent()
        } else {
            t::shell::pinned()
        };
        if instances.is_empty() {
            instances = self.recent_instances.to_vec();
        }
        if !instances.is_empty() {
            if !iconized {
                pinned = pinned.child(
                    div()
                        .px(px(10.0))
                        .pb_1()
                        .font_family(display_font(cx))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(token_color("text-faint", cx).unwrap_or(cx.theme().muted_foreground))
                        .child(heading),
                );
            }
            let art_size = if is_pixel(cx) { 24 } else { 20 };
            for instance in &instances {
                let name = instance.name.clone();
                let selected = *page_type == PageType::InstancePage { name: name.clone() };
                let size_px = px(art_size as f32);
                let art = if let Some(icon) = instance.icon.clone() {
                    let transform = png_render_cache::ImageTransformation::Resize {
                        width: art_size,
                        height: art_size,
                    };
                    png_render_cache::render_with_transform(icon, transform, cx)
                        .size(size_px)
                        .min_w(size_px)
                        .min_h(size_px)
                        .into_any_element()
                } else {
                    let icon_path = instance
                        .configuration
                        .instance_fallback_icon
                        .map(|s| s.as_str())
                        .unwrap_or("icons/box.svg");
                    Icon::default()
                        .path(crate::icon::themed_icon_path(icon_path))
                        .size(size_px)
                        .min_w(size_px)
                        .min_h(size_px)
                        .into_any_element()
                };
                let running = matches!(instance.status, InstanceStatus::Running | InstanceStatus::Launching);
                let dot = running.then(|| {
                    let color = token_color("success", cx).unwrap_or(cx.theme().success);
                    div()
                        .size(px(6.0))
                        .flex_none()
                        .bg(color)
                        .when(!is_pixel(cx), |this| this.rounded_full())
                        .into_any_element()
                });
                let item = nav_item(name.clone(), art, name.clone(), selected, iconized, dot, cx);
                pinned = pinned.child(
                    keyboard_focus(item, name.clone().into(), window, cx)
                        .on_click(cx.listener(move |launcher, _, window, cx| {
                            launcher.switch_page(
                                PageType::InstancePage { name: name.clone() },
                                &[PageType::Instances],
                                window,
                                cx,
                            );
                        }))
                        .context_menu({
                            let (instance, data) = (instance.clone(), self.data.clone());
                            move |menu, _, cx| crate::instance_menu::build(menu, &instance, &data, cx)
                        }),
                );
            }
        }

        let body = v_flex()
            .flex_1()
            .min_h_0()
            .px(px(10.0))
            .gap(token_px("space-4", 16.0, cx))
            .child(nav)
            .child(pinned)
            .overflow_y_scrollbar();

        let sidebar_bg = token_color("sidebar", cx)
            .unwrap_or(cx.theme().sidebar)
            .opacity(InterfaceConfig::get(cx).bg_opacity());
        let border = token_color("border", cx).unwrap_or(cx.theme().border);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);

        Some(
            v_flex()
                .size_full()
                .min_size_full()
                .max_size_full()
                .bg(sidebar_bg)
                .border_r(border_width)
                .border_color(border)
                .text_color(token_color("text", cx).unwrap_or(cx.theme().sidebar_foreground))
                .child(self.render_shell_header(iconized, window, cx))
                .child(body)
                .child(self.render_shell_account(iconized, cx))
                .into_any_element(),
        )
    }

    /// A pinned instance's page selects the pinned row, not Instances.
    fn is_pinned_page(&self, page_type: &PageType, cx: &App) -> bool {
        match page_type {
            PageType::InstancePage { name } => {
                let pinned = crate::instance_menu::pinned(&self.data, cx);
                let shown = if pinned.is_empty() {
                    &self.recent_instances[..]
                } else {
                    &pinned[..]
                };
                shown.iter().any(|instance| &instance.name == name)
            },
            _ => false,
        }
    }

    /// The Pandora mark and name. Also the window's drag area, as the old header was.
    fn render_shell_header(&self, iconized: bool, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drag_state = window.use_keyed_state("sidebar-header-drag-state", cx, |_, _| TitleBarState::default());
        let mark_size = if is_pixel(cx) { px(24.0) } else { px(22.0) };
        h_flex()
            .id("sidebar-header")
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down_out(window.listener_for(&drag_state, |state, _, _, _| state.should_move = false))
            .when(cfg!(target_os = "linux"), |this| {
                this.on_double_click(|_, window, _| window.zoom_window())
            })
            .when(cfg!(target_os = "macos"), |this| {
                this.on_double_click(|_, window, _| window.titlebar_double_click())
            })
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&drag_state, |state, _, _, _| state.should_move = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&drag_state, |state, _, _, _| state.should_move = false),
            )
            .on_mouse_move(window.listener_for(&drag_state, |state, _, window, _| {
                if state.should_move {
                    state.should_move = false;
                    window.start_window_move();
                }
            }))
            .when_else(cfg!(target_os = "macos"), |this| this.pt(px(41.0)), |this| this.pt(px(14.0)))
            .pb(token_px("space-4", 16.0, cx))
            .px(px(16.0))
            .gap(px(10.0))
            .w_full()
            .when(iconized, |this| this.justify_center().px_0())
            .font_family(display_font(cx))
            .text_size(px(19.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(Icon::new(PandoraIcon::Pandora).size(mark_size).flex_none())
            .when(!iconized, |this| this.child(t::common::app_name()))
    }

    /// Your head, name and account type, with the settings gear beside it.
    fn render_shell_account(&self, iconized: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let accounts = self.data.accounts.read(cx);
        let config = InterfaceConfig::get(cx);
        let (head, name) = if let Some(account) = &accounts.selected_account {
            let name: SharedString = account.username(config.hide_usernames);
            let head = if config.hide_skins {
                img(ImageSource::Resource(Resource::Embedded("images/hidden_head.png".into())))
            } else if let Some(head) = &account.head {
                let resize = png_render_cache::ImageTransformation::Resize { width: 32, height: 32 };
                png_render_cache::render_with_transform(head.clone(), resize, cx)
            } else {
                img(ImageSource::Resource(Resource::Embedded("images/default_head.png".into())))
            };
            (head, name)
        } else {
            (
                img(ImageSource::Resource(Resource::Embedded("images/default_head.png".into()))),
                t::account::none().into(),
            )
        };

        let hover = token_color("bg-hover", cx).unwrap_or(cx.theme().sidebar_accent);
        let account_button = h_flex()
            .id("account-button")
            .when(!iconized, |this| this.flex_1().min_w_0())
            .p(px(6.0))
            .gap(px(10.0))
            .when(!is_pixel(cx), |this| this.rounded(cx.theme().radius))
            .hover(move |this| this.bg(hover))
            .cursor_pointer()
            .child(head.size(px(28.0)).min_w(px(28.0)).min_h(px(28.0)))
            .when(!iconized, |this| {
                this.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .child(ShrinkingText::new(name)),
                )
            })
            .on_click({
                let data = self.data.clone();
                move |_, window, cx| {
                    if data.accounts.read(cx).accounts.is_empty() {
                        crate::root::start_new_account_login(&data.backend_handle, window, cx);
                        return;
                    }
                    let build = crate::modals::accounts::build_accounts_sheet(&data, window, cx);
                    window.open_sheet_at(gpui_component::Placement::Left, cx, build);
                }
            });

        let settings = PxButton::new("settings-button").ghost().icon(PandoraIcon::Settings).on_click({
            let data = self.data.clone();
            move |_, window, cx| crate::settings::open_settings_window(window, &data, cx)
        });

        h_flex()
            .p(px(10.0))
            .gap_1()
            .w_full()
            .when(iconized, |this| this.flex_col().items_center())
            .child(account_button)
            .child(settings)
    }
}
