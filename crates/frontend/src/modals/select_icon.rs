use crate::component::pixel_button::{PixelButton as _, PxButtonKind};
use crate::component::pixel_dialog::PixelDialog;
use std::sync::Arc;

use bridge::message::EmbeddedOrRaw;
use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable, WindowExt,
    button::{Button, ButtonVariants},
    notification::NotificationType,
    v_flex,
};
use parking_lot::RwLock;

use crate::icon::PandoraIcon;

pub fn open_select_icon(selected: Box<dyn FnOnce(EmbeddedOrRaw, &mut App)>, window: &mut Window, cx: &mut App) {
    let select_file_task = Arc::new(RwLock::new(Task::ready(())));
    let selected = Arc::new(RwLock::new(Some(selected)));
    window.open_dialog(cx, move |dialog, _, cx| {
        let icons = ICONS.iter().enumerate().map(|(index, icon)| {
            let icon = *icon;
            Button::new(index)
                .success()
                .icon(Icon::default().path(crate::icon::themed_icon_path(icon)))
                .with_size(px(64.0))
                .on_click({
                    let selected = selected.clone();
                    move |_, window, cx| {
                        if let Some(selected) = selected.write().take() {
                            (selected)(EmbeddedOrRaw::Embedded(icon.into()), cx);
                        }
                        window.close_dialog(cx);
                    }
                })
                .pixel(PxButtonKind::Secondary)
        });

        let grid = div().grid().grid_cols(6).w_full().max_h_128().gap_2().children(icons);

        let content = v_flex()
            .size_full()
            .gap_2()
            .child(
                Button::new("custom_icon")
                    .success()
                    .label(t::common::custom_icon())
                    .icon(PandoraIcon::File)
                    .on_click({
                        let selected = selected.clone();
                        let select_file_task = select_file_task.clone();
                        move |_, window, cx| {
                            let receiver = cx.prompt_for_paths(PathPromptOptions {
                                files: true,
                                directories: false,
                                multiple: false,
                                prompt: Some(t::instance::select_icon().into()),
                            });

                            let selected = selected.clone();
                            let svg_renderer = cx.svg_renderer();
                            *select_file_task.write() = window.spawn(cx, async move |cx| {
                                let Ok(Ok(Some(result))) = receiver.await else {
                                    return;
                                };
                                let Some(path) = result.first() else {
                                    return;
                                };
                                let Ok(bytes) = std::fs::read(path) else {
                                    return;
                                };
                                let png = cx
                                    .background_spawn(async move { crate::icon_picture::to_png(bytes, &svg_renderer) })
                                    .await;
                                _ = cx.update(move |window, cx| {
                                    let Some(bytes) = png else {
                                        window.push_notification(
                                            (NotificationType::Error, t::instance::not_a_picture()),
                                            cx,
                                        );
                                        return;
                                    };
                                    if let Some(selected) = selected.write().take() {
                                        (selected)(EmbeddedOrRaw::Raw(bytes.into()), cx);
                                    }
                                    window.close_dialog(cx);
                                });
                            });
                        }
                    })
                    .pixel(PxButtonKind::Secondary),
            )
            .child(grid);

        dialog.pixel_title(t::instance::select_icon(), cx).child(content)
    });
}

static ICONS: &[&'static str] = &[
    "icons/box.svg",
    "icons/swords.svg",
    "icons/camera.svg",
    "icons/brush.svg",
    "icons/house.svg",
    "icons/anvil.svg",
    "icons/archive.svg",
    "icons/asterisk.svg",
    "icons/award.svg",
    "icons/book.svg",
    "icons/bot.svg",
    "icons/briefcase.svg",
    "icons/bug.svg",
    "icons/building-2.svg",
    "icons/carrot.svg",
    "icons/cat.svg",
    "icons/compass.svg",
    "icons/cpu.svg",
    "icons/dollar-sign.svg",
    "icons/eye.svg",
    "icons/feather.svg",
    "icons/heart.svg",
    "icons/moon.svg",
    "icons/palette.svg",
    "icons/scroll.svg",
    "icons/square-terminal.svg",
    "icons/tree-pine.svg",
    "icons/wand-sparkles.svg",
    "icons/zap.svg",
];
