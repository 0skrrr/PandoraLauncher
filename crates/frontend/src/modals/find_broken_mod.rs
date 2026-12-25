//! Guides the user through finding the mod that breaks an instance. The backend picks which mods
//! are on for each attempt; the user plays and tells whether the problem is still there.

use bridge::{
    instance::{InstanceID, InstanceStatus},
    message::MessageToBackend,
    mod_search::ModSearchStatus,
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, v_flex};
use rustc_hash::FxHashMap;

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog},
    entity::{DataEntities, instance::InstanceEntry},
    pages::home_page::card_frame,
};

#[derive(Default)]
struct ModSearches(FxHashMap<InstanceID, ModSearch>);

impl Global for ModSearches {}

#[derive(Clone)]
struct ModSearch {
    status: ModSearchStatus,
    /// The game crashed since the last answer.
    crashed: bool,
}

fn search(id: InstanceID, cx: &App) -> Option<ModSearch> {
    cx.try_global::<ModSearches>()?.0.get(&id).cloned()
}

pub fn set_status(id: InstanceID, status: Option<ModSearchStatus>, cx: &mut App) {
    let searches = &mut cx.default_global::<ModSearches>().0;
    match status {
        Some(status) => _ = searches.insert(id, ModSearch { status, crashed: false }),
        None => _ = searches.remove(&id),
    }
    cx.refresh_windows();
}

/// Shows the search instead of the crash window when a game crashes during a search.
/// Returns whether there is one.
pub fn game_crashed(id: InstanceID, data: &DataEntities, window: &mut Window, cx: &mut App) -> bool {
    let searches = &mut cx.default_global::<ModSearches>().0;
    let Some(ModSearch {
        status: ModSearchStatus::Testing { .. },
        crashed,
    }) = searches.get_mut(&id)
    else {
        return false;
    };
    *crashed = true;
    window.close_all_dialogs(cx);
    open(id, data.clone(), window, cx);
    true
}

/// A line on the instance page while a search is going on, because half of the mods are off then.
pub fn notice(entry: &InstanceEntry, data: &DataEntities, cx: &App) -> Option<AnyElement> {
    let ModSearchStatus::Testing {
        mods_on, mods_total, ..
    } = search(entry.id, cx)?.status
    else {
        return None;
    };
    let (id, data) = (entry.id, data.clone());
    let content = h_flex()
        .w_full()
        .gap_3()
        .px_3()
        .py_2()
        .child(div().flex_1().child(t::mod_search::notice(mods_on, mods_total)))
        .child(
            PxButton::new("continue-mod-search")
                .label(t::mod_search::continue_())
                .on_click(move |_, window, cx| open(id, data.clone(), window, cx)),
        );
    Some(card_frame(cx).render("mod-search-notice", content, cx).w_full().into_any_element())
}

pub fn open(id: InstanceID, data: DataEntities, window: &mut Window, cx: &mut App) {
    let Some(entry) = data.instances.read(cx).entries.get(&id).cloned() else {
        return;
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let send = |message: fn(InstanceID) -> MessageToBackend| {
            let backend_handle = data.backend_handle.clone();
            move |_: &ClickEvent, _: &mut Window, _: &mut App| backend_handle.send(message(id))
        };
        let (name, idle) = {
            let entry = entry.read(cx);
            (entry.name.clone(), entry.status == InstanceStatus::NotRunning)
        };
        let muted = cx.theme().muted_foreground;
        let text = |text: SharedString| div().child(text);
        let hint = |text: SharedString| div().text_color(muted).child(text);
        let buttons = h_flex().w_full().gap_2().justify_end();
        let close = |label: &'static str| {
            PxButton::new("mod-search-close").primary().label(label).on_click(move |_, window, cx| {
                set_status(id, None, cx);
                window.close_dialog(cx);
            })
        };

        let content = v_flex().w_full().gap_4();
        let content = match search(id, cx) {
            None => content
                .child(text(t::mod_search::intro().into()))
                .child(hint(t::mod_search::intro_restore().into()))
                .child(
                    buttons.child(
                        PxButton::new("mod-search-start")
                            .primary()
                            .label(t::mod_search::start())
                            .disabled(!idle)
                            .on_click(send(|id| MessageToBackend::StartModSearch { id })),
                    ),
                ),
            Some(ModSearch {
                status:
                    ModSearchStatus::Testing {
                        mods_on,
                        mods_total,
                        attempt,
                        attempts,
                    },
                crashed,
            }) => content
                .child(hint(t::mod_search::attempt(attempt, attempts, mods_on, mods_total).into()))
                .child(text(
                    if crashed {
                        t::mod_search::crashed()
                    } else {
                        t::mod_search::question()
                    }
                    .into(),
                ))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            PxButton::new("mod-search-broken")
                                .label(t::mod_search::still_broken())
                                .disabled(!idle)
                                .on_click(send(|id| MessageToBackend::AnswerModSearch { id, still_broken: true })),
                        )
                        .child(
                            PxButton::new("mod-search-works").label(t::mod_search::works()).disabled(!idle).on_click(
                                send(|id| MessageToBackend::AnswerModSearch {
                                    id,
                                    still_broken: false,
                                }),
                            ),
                        ),
                )
                .child(
                    buttons
                        .child(
                            PxButton::new("mod-search-stop")
                                .ghost()
                                .label(t::mod_search::stop())
                                .disabled(!idle)
                                .on_click({
                                    let stop = send(|id| MessageToBackend::StopModSearch { id });
                                    move |event, window, cx| {
                                        stop(event, window, cx);
                                        window.close_dialog(cx);
                                    }
                                }),
                        )
                        .child(
                            PxButton::new("mod-search-play")
                                .primary()
                                .label(t::shell::play())
                                .disabled(!idle)
                                .on_click({
                                    let (name, data) = (name.clone(), data.clone());
                                    move |_, window, cx| {
                                        crate::root::start_instance(id, name.clone(), None, &data, window, cx)
                                    }
                                }),
                        ),
                ),
            Some(ModSearch {
                status: ModSearchStatus::Found { mods, turned_off },
                ..
            }) => content
                .child(text(match &*mods {
                    [one] => t::mod_search::found(one).into(),
                    several => t::mod_search::found_together(&several.join(", ")).into(),
                }))
                .child(hint(t::mod_search::turned_off(&turned_off.join(", ")).into()))
                .child(buttons.child(close(t::mod_search::done()))),
            Some(ModSearch {
                status: ModSearchStatus::NotMods,
                ..
            }) => content
                .child(text(t::mod_search::not_mods().into()))
                .child(buttons.child(close(t::mod_search::done()))),
        };

        dialog.pixel_title(t::mod_search::title(), cx).line_height(rems(1.25)).child(content)
    });
}
