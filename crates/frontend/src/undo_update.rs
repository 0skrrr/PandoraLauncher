//! Undoing the last update of an instance's mods, resource packs and shaders.

use bridge::{instance::InstanceID, message::MessageToBackend, undo_update::LastUpdate};
use gpui::{prelude::*, *};
use gpui_component::{WindowExt, menu::PopupMenuItem, v_flex};
use rustc_hash::FxHashMap;

use crate::{component::pixel_button::PxButton, entity::DataEntities};

#[derive(Default)]
struct LastUpdates(FxHashMap<InstanceID, LastUpdate>);

impl Global for LastUpdates {}

pub fn set_last_update(id: InstanceID, last_update: Option<LastUpdate>, cx: &mut App) {
    let updates = &mut cx.default_global::<LastUpdates>().0;
    match last_update {
        Some(last_update) => _ = updates.insert(id, last_update),
        None => _ = updates.remove(&id),
    }
    cx.refresh_windows();
}

fn last_update(id: InstanceID, cx: &App) -> Option<&LastUpdate> {
    cx.try_global::<LastUpdates>()?.0.get(&id)
}

/// The item in the instance's ••• menu, if there's an update to undo.
pub fn menu_item(id: InstanceID, data: &DataEntities, cx: &App) -> Option<PopupMenuItem> {
    let count = last_update(id, cx)?.count;
    let backend_handle = data.backend_handle.clone();
    Some(
        PopupMenuItem::new(t::undo_update::menu(count))
            .on_click(move |_, _, _| backend_handle.send(MessageToBackend::UndoLastUpdate { id })),
    )
}

/// Offered when the game crashes, because an update may be the reason.
pub fn crash_hint(id: InstanceID, data: &DataEntities, cx: &App) -> Option<impl IntoElement + use<>> {
    let last_update = last_update(id, cx)?;
    let date = last_update.date.get(..16)?.replace('.', ":");
    let backend_handle = data.backend_handle.clone();
    Some(
        v_flex().gap_2().items_start().child(t::undo_update::crash_hint(&date)).child(
            PxButton::new("crash-undo-update")
                .label(t::undo_update::menu(last_update.count))
                .on_click(move |_, window, cx| {
                    backend_handle.send(MessageToBackend::UndoLastUpdate { id });
                    window.close_dialog(cx);
                }),
        ),
    )
}
