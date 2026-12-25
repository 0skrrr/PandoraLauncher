//! Offers to remove mods that were only added for a mod that is gone now.

use std::sync::Arc;

use bridge::{dependencies::UnusedMod, handle::BackendHandle, instance::InstanceID, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, v_flex};

use crate::component::{pixel_button::PxButton, pixel_dialog::PixelDialog};

pub fn open(id: InstanceID, mods: Vec<UnusedMod>, backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let files: Vec<Arc<str>> = mods.iter().map(|unused| unused.file.clone()).collect();
    let names: Vec<SharedString> = mods.into_iter().map(|unused| unused.name.into()).collect();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (files, backend_handle) = (files.clone(), backend_handle.clone());
        dialog.pixel_title(t::unused_mods::title(), cx).line_height(rems(1.25)).child(
            v_flex()
                .w_full()
                .gap_4()
                .child(t::unused_mods::intro())
                .child(v_flex().id("unused-mods").max_h_64().overflow_y_scroll().gap_1().children(names.clone()))
                .child(div().text_color(cx.theme().muted_foreground).child(t::unused_mods::recently_deleted()))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(
                            PxButton::new("keep-unused")
                                .ghost()
                                .label(t::unused_mods::keep())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(PxButton::new("remove-unused").primary().label(t::unused_mods::remove()).on_click(
                            move |_, window, cx| {
                                backend_handle.send(MessageToBackend::RemoveUnusedMods {
                                    id,
                                    files: files.clone(),
                                });
                                window.close_dialog(cx);
                            },
                        )),
                ),
        )
    });
}
