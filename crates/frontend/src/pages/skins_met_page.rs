//! The skins of players you met, newest first.

use std::ops::Range;

use bridge::{
    message::{MessageToBackend, UrlOrFile},
    modal_action::ModalAction,
    skins_met::SkinMet,
};
use chrono::{DateTime, Local};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    scroll::Scrollbar,
    v_flex,
};
use schema::minecraft_profile::SkinVariant;

use crate::{
    component::{
        pixel::{Frame, FrameColors, keyboard_focus, token_color},
        pixel_button::{PixelButton, PxButton, PxButtonKind},
        pixel_field::PixelField,
        player_model_widget::PlayerModelWidget,
    },
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
    modals::generic::show_modal,
    pages::page::Page,
    skin_renderer::determine_skin_variant,
    skin_thumbnail_cache::{SkinThumbnailCache, THUMB_HEIGHT, THUMB_WIDTH},
};

const GAP: Pixels = px(12.0);
const CELL: Pixels = px(144.0);
/// The scrollbar is drawn over the right side of the list.
const SCROLLBAR_WIDTH: Pixels = px(20.0);

pub struct SkinsMetPage {
    data: DataEntities,
    /// `None` while looking for them.
    all: Option<Vec<SkinMet>>,
    _find_task: Task<()>,
    /// The ones of the chosen instance, whose player has the name searched for.
    shown: Vec<SkinMet>,
    only: Option<SharedString>,
    search: Entity<InputState>,
    _search_changed: Subscription,
    selected: Option<SkinMet>,
    model: Option<Entity<PlayerModelWidget>>,
    thumbnails: Entity<SkinThumbnailCache>,
    /// Room for a row of skins.
    width: Pixels,
    scroll_handle: UniformListScrollHandle,
}

fn instance_name(met: &SkinMet) -> SharedString {
    met.instance
        .clone()
        .map_or_else(|| t::skins_met::unknown_instance().into(), SharedString::from)
}

/// Everyone known to wear it.
fn players(met: &SkinMet, cx: &App) -> Option<SharedString> {
    (!met.players.is_empty() && !InterfaceConfig::get(cx).hide_usernames).then(|| met.players.join(", ").into())
}

fn variant(met: &SkinMet) -> SkinVariant {
    determine_skin_variant(&met.skin).unwrap_or(SkinVariant::Classic)
}

impl SkinsMetPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (channel, found) = tokio::sync::oneshot::channel();
        data.backend_handle.send(MessageToBackend::FindSkinsMet { channel });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t::skins_met::search()).clean_on_escape());
        let search_changed = cx.subscribe(&search, |page: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                page.filter(cx);
            }
        });
        Self {
            data: data.clone(),
            all: None,
            _find_task: Self::show_found(found, cx),
            shown: Vec::new(),
            only: None,
            search,
            _search_changed: search_changed,
            selected: None,
            model: None,
            thumbnails: SkinThumbnailCache::new(cx),
            width: px(0.0),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    fn show_found(found: tokio::sync::oneshot::Receiver<Vec<SkinMet>>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |page, cx| {
            let Ok(found) = found.await else { return };
            _ = page.update(cx, |page, cx| {
                let selected = page
                    .selected
                    .as_ref()
                    .and_then(|selected| found.iter().find(|met| met.path == selected.path));
                if let Some(met) = selected.or(found.first()) {
                    page.select(met.clone(), cx);
                }
                page.all = Some(found);
                page.filter(cx);
            });
        })
    }

    fn find_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let modal_action = ModalAction::default();
        let (channel, found) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::FindSkinNames {
            channel,
            modal_action: modal_action.clone(),
        });
        self._find_task = Self::show_found(found, cx);
        show_modal(
            window,
            cx,
            t::skins_met::find_names().into(),
            t::skins_met::find_names_error().into(),
            modal_action,
        );
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let search = self.search.read(cx).value().trim().to_lowercase();
        self.shown = self
            .all
            .iter()
            .flatten()
            .filter(|met| self.only.is_none() || self.only == Some(instance_name(met)))
            .filter(|met| {
                search.is_empty() || players(met, cx).is_some_and(|players| players.to_lowercase().contains(&search))
            })
            .cloned()
            .collect();
        cx.notify();
    }

    fn select(&mut self, met: SkinMet, cx: &mut Context<Self>) {
        match &self.model {
            Some(model) => model.update(cx, |model, cx| model.set_skin(cx, met.skin.clone(), variant(&met))),
            None => self.model = Some(cx.new(|cx| PlayerModelWidget::new(cx, met.skin.clone()))),
        }
        self.selected = Some(met);
        cx.notify();
    }

    fn columns(&self) -> usize {
        (((self.width + GAP) / (CELL + GAP)) as usize).max(1)
    }

    fn render_rows(&mut self, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let columns = self.columns();
        rows.map(|row| {
            h_flex()
                .items_start()
                .gap(GAP)
                .pb(GAP)
                .children((row * columns..(row + 1) * columns).filter_map(|index| self.render_skin(index, window, cx)))
        })
        .collect()
    }

    fn render_skin(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let met = self.shown.get(index)?;
        let selected = self.selected.as_ref().is_some_and(|selected| selected.path == met.path);
        let thumbnail = self.thumbnails.update(cx, |cache, cx| cache.get_or_queue(&met.skin, variant(met), cx));

        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let text = token_color("text", cx).unwrap_or(theme.foreground);
        let border = if selected {
            text
        } else {
            token_color("border", cx).unwrap_or(theme.border)
        };
        let hover = if selected {
            text
        } else {
            token_color("border-strong", cx).unwrap_or(theme.muted_foreground)
        };
        let fill = token_color("bg-elevated", cx).unwrap_or(theme.background);
        let colors = |border| FrameColors {
            fill: Some(fill),
            border: Some(border),
            ..Default::default()
        };

        let id = ElementId::from(("skin-met", index));
        let group: SharedString = format!("skin-met-{index}").into();
        let picture = div()
            .size(CELL)
            .flex()
            .items_center()
            .justify_center()
            .when_some(thumbnail, |this, image| {
                this.child(img(image).w(px(THUMB_WIDTH as f32)).h(px(THUMB_HEIGHT as f32)))
            });
        let frame = Frame::new(colors(border)).hover(colors(hover)).render(group.clone(), picture, cx);
        let date = DateTime::<Local>::from(met.seen).format("%d/%m/%Y").to_string();

        let cell = div()
            .id(id.clone())
            .group(group)
            .w(CELL)
            .flex_none()
            .cursor_pointer()
            .child(frame)
            .child(div().pt_1().text_sm().truncate().map(|this| match players(met, cx) {
                Some(players) => this.child(players),
                None => this.text_color(muted).child(t::skins_met::unknown_player()),
            }))
            .child(div().text_sm().text_color(muted).truncate().child(instance_name(met)))
            .child(div().text_sm().text_color(muted).child(date))
            .on_click(cx.listener({
                let met = met.clone();
                move |page, _, _, cx| page.select(met.clone(), cx)
            }));
        Some(keyboard_focus(cell, id, window, cx))
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut names: Vec<_> = self.all.iter().flatten().map(instance_name).collect();
        names.sort();
        names.dedup();
        let page = cx.entity();
        Button::new("skins-met-in")
            .label(self.only.clone().unwrap_or_else(|| t::screenshots::all_instances().into()))
            .icon(PandoraIcon::ChevronDown)
            .pixel(PxButtonKind::Secondary)
            .dropdown_menu(move |menu, window, _| {
                let item = |label: SharedString, only: Option<SharedString>| {
                    PopupMenuItem::new(label).on_click(window.listener_for(&page, move |page, _, _, cx| {
                        page.only = only.clone();
                        page.filter(cx);
                    }))
                };
                let menu = menu.item(item(t::screenshots::all_instances().into(), None));
                names.iter().fold(menu, |menu, name| menu.item(item(name.clone(), Some(name.clone()))))
            })
    }

    /// The chosen skin on a player, and what to do with it.
    fn render_selected(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (met, model) = (self.selected.as_ref()?, self.model.clone()?);
        let has_it = self.data.use_skin_library(cx).is_some_and(|library| library.skins.contains(&met.skin));
        let label = if has_it {
            t::skins_met::added()
        } else {
            t::skins_met::add()
        };
        let (backend, path) = (self.data.backend_handle.clone(), met.path.clone());
        let add = PxButton::new("add-skin-met")
            .primary()
            .icon(PandoraIcon::Plus)
            .label(label)
            .disabled(has_it)
            .on_click(move |_, _, _| {
                backend.send(MessageToBackend::AddToSkinLibrary {
                    source: UrlOrFile::File {
                        path: path.to_path_buf(),
                    },
                });
            });
        let skin = met.clone();
        let edit = PxButton::new("edit-skin-met")
            .icon(PandoraIcon::Pencil)
            .label(t::skin_editor::edit())
            .on_click(move |_, window, cx| {
                crate::skin_editor::edit(&skin.skin, variant(&skin), window, cx);
            });
        Some(v_flex().h_full().flex_none().gap_4().child(add).child(edit).child(model))
    }
}

impl Page for SkinsMetPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        false
    }
}

impl Render for SkinsMetPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(all) = &self.all else {
            return h_flex().size_full().items_start().p_6().text_color(muted).child(t::skins_met::looking());
        };
        if all.is_empty() {
            return h_flex().size_full().items_start().p_6().text_color(muted).child(t::skins_met::none());
        }

        let page = cx.weak_entity();
        let measure = canvas(
            move |bounds, _, cx| {
                _ = page.update(cx, |page, cx| {
                    let width = bounds.size.width - SCROLLBAR_WIDTH;
                    if page.width != width {
                        page.width = width;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let rows = self.shown.len().div_ceil(self.columns());
        let list = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(self.render_filter(cx))
                    .child(Input::new(&self.search).w(px(200.0)).pixel_field(cx))
                    .child(
                        PxButton::new("find-names")
                            .icon(PandoraIcon::Search)
                            .label(t::skins_met::find_names())
                            .on_click(cx.listener(|page, _, window, cx| page.find_names(window, cx))),
                    )
                    .child(div().text_color(muted).child(t::skins_met::count(self.shown.len()))),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(measure)
                    .when(self.width > px(0.0), |this| {
                        this.child(
                            uniform_list("skins-met", rows, cx.processor(Self::render_rows))
                                .size_full()
                                .track_scroll(&self.scroll_handle),
                        )
                    })
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            );
        h_flex()
            .size_full()
            .items_start()
            .p_6()
            .pr_2()
            .gap_6()
            .children(self.render_selected(cx))
            .child(list)
    }
}
