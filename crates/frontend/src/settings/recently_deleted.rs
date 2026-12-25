//! The Recently deleted list on the Files settings page.

use bridge::{
    message::MessageToBackend,
    recently_deleted::{FOLDER, split_entry_name},
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme, button::Button, h_flex, v_flex};

use crate::{
    FrontendDirectories,
    component::pixel_button::{PixelButton as _, PxButtonKind},
    settings::SettingsRoot,
};

/// Lists what's in the Recently deleted folder, newest first, each with a Restore button.
pub(super) fn render(cx: &mut Context<SettingsRoot>) -> AnyElement {
    let folder = FrontendDirectories::global(cx).root_folder.join(FOLDER);

    let mut entries: Vec<String> = std::fs::read_dir(&folder)
        .map(|entries| entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    entries.retain(|entry| split_entry_name(entry).is_some());
    entries.sort_unstable_by(|a, b| b.cmp(a));

    let mut list = v_flex().gap_1();
    if entries.is_empty() {
        list = list.child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(t::settings::files::recently_deleted_empty()),
        );
    }
    for (index, entry) in entries.into_iter().enumerate() {
        let Some((date, name)) = split_entry_name(&entry) else {
            continue;
        };
        let (name, date) = (SharedString::from(name.to_string()), SharedString::from(date.replace('.', ":")));
        // Only instances can be restored from here. Files that sync replaced or removed are
        // listed too, and can be found with Open folder.
        let is_instance = folder.join(&entry).join("info_v1.json").is_file();
        let entry: std::sync::Arc<str> = entry.into();
        list = list.child(
            h_flex()
                .gap_2()
                .justify_between()
                .child(
                    v_flex()
                        .child(name)
                        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(date)),
                )
                .when(is_instance, |row| {
                    row.child(
                        Button::new(("restore-deleted", index))
                            .label(t::settings::files::restore())
                            .on_click(cx.listener(move |root, _, _, _| {
                                root.backend_handle
                                    .send(MessageToBackend::RestoreDeletedInstance { entry: entry.clone() });
                            }))
                            .pixel(PxButtonKind::Secondary),
                    )
                }),
        );
    }

    v_flex()
        .gap_2()
        .child(list)
        .child(
            Button::new("open-recently-deleted")
                .label(t::settings::files::open_recently_deleted())
                .on_click(move |_, window, cx| {
                    crate::open_folder(&folder, window, cx);
                })
                .pixel(PxButtonKind::Secondary),
        )
        .into_any_element()
}
