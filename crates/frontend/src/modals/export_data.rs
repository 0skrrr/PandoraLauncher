//! Saves everything that Pandora keeps as one zip file, in the Downloads folder if the user doesn't choose another.

use std::path::PathBuf;

use bridge::{
    data_export::{DataFound, DataKind},
    handle::BackendHandle,
    message::MessageToBackend,
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt,
    button::Button,
    h_flex,
    notification::{Notification, NotificationType},
    spinner::Spinner,
    v_flex,
};

use crate::{
    component::{
        path_label::PathLabel,
        pixel_button::{PixelButton as _, PxButton, PxButtonKind},
        pixel_dialog::PixelDialog,
        pixel_toggle::PxToggle,
    },
    labelled,
    modals::{generic::show_modal, world::format_size},
};

struct ExportData {
    backend_handle: BackendHandle,
    /// `None` while Pandora is looking.
    found: Option<DataFound>,
    leave_out: Vec<DataKind>,
    folder: PathLabel,
    _task: Task<()>,
}

pub fn open(backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let (channel, found) = tokio::sync::oneshot::channel();
    backend_handle.send(MessageToBackend::FindData { channel });
    let downloads = directories::UserDirs::new()
        .map(|dirs| dirs.download_dir().map_or_else(|| dirs.home_dir().join("Downloads"), PathBuf::from));
    let view = cx.new(|cx| ExportData {
        backend_handle,
        found: None,
        leave_out: Vec::new(),
        folder: PathLabel::new(downloads.unwrap_or_default(), true),
        _task: cx.spawn(async move |view, cx| {
            let found = found.await.unwrap_or_default();
            _ = view.update(cx, |view: &mut ExportData, cx| {
                view.found = Some(found);
                cx.notify();
            });
        }),
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::export_data::title(), cx)
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

impl ExportData {
    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(folder) = paths.into_iter().next() else { return };
            _ = view.update(cx, |view, cx| {
                view.folder = PathLabel::new(folder, true);
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, kinds: Vec<DataKind>, window: &mut Window, cx: &mut App) {
        let modal_action = ModalAction::default();
        let (channel, saved) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::ExportData {
            kinds,
            folder: self.folder.path().to_path_buf(),
            modal_action: modal_action.clone(),
            channel,
        });
        window.close_dialog(cx);
        show_modal(window, cx, t::export_data::saving().into(), t::export_data::error().into(), modal_action);
        let settings = window.window_handle();
        cx.spawn(async move |cx| {
            let Ok(Some(path)) = saved.await else { return };
            let shown =
                settings.update(cx, |_, window, cx| window.push_notification(saved_notification(path.clone()), cx));
            if shown.is_err() {
                // The settings were closed in the meantime.
                cx.update(|cx| cx.reveal_path(&path));
            }
        })
        .detach();
    }
}

fn saved_notification(path: PathBuf) -> Notification {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Notification::new()
        .with_type(NotificationType::Success)
        .message(t::export_data::saved(&name))
        .autohide(false)
        .action(move |_, _, cx| {
            let path = path.clone();
            Button::new("show-export").label(t::export_data::show()).on_click(cx.listener(
                move |notification, _, window, cx| {
                    cx.reveal_path(&path);
                    notification.dismiss(window, cx);
                },
            ))
        })
}

impl Render for ExportData {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(found) = &self.found else {
            return v_flex().child(h_flex().gap_2().child(Spinner::new()).child(t::export_data::looking()));
        };
        let rows = found.sizes.iter().enumerate().filter_map(|(index, (kind, size))| {
            let kind = *kind;
            Some(
                h_flex()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(name(kind)?))
                    .child(format_size(*size))
                    .child(PxToggle::new(("export", index)).checked(!self.leave_out.contains(&kind)).on_click(
                        cx.listener(move |view, include, _, cx| {
                            view.leave_out.retain(|left_out| *left_out != kind);
                            if !include {
                                view.leave_out.push(kind);
                            }
                            cx.notify();
                        }),
                    )),
            )
        });
        let chosen: Vec<_> = found.sizes.iter().filter(|(kind, _)| !self.leave_out.contains(kind)).copied().collect();
        let total = chosen.iter().map(|(_, size)| size).sum();
        // The settings window is small, so this has to stay short.
        v_flex()
            .w_full()
            .gap_3()
            .child(t::export_data::intro())
            .child(v_flex().gap_2().children(rows))
            .child(div().text_sm().text_color(muted).child(t::export_data::sign_in()))
            .child(labelled(
                t::export_data::folder(),
                self.folder
                    .button("export-folder")
                    .on_click(cx.listener(|view, _, window, cx| view.choose_folder(window, cx)))
                    .pixel(PxButtonKind::Secondary),
            ))
            .child(
                h_flex().justify_end().child(
                    PxButton::new("export")
                        .primary()
                        .label(t::export_data::save(&format_size(total)))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.save(chosen.iter().map(|(kind, _)| *kind).collect(), window, cx);
                        })),
                ),
            )
    }
}

/// The settings are always saved, so they have no row.
fn name(kind: DataKind) -> Option<&'static str> {
    Some(match kind {
        DataKind::Instances => t::export_data::instances(),
        DataKind::Synced => t::export_data::synced(),
        DataKind::Skins => t::export_data::skins(),
        DataKind::Bedrock => t::export_data::bedrock(),
        DataKind::RecentlyDeleted => t::export_data::recently_deleted(),
        DataKind::Game => t::export_data::game(),
        DataKind::Settings => return None,
    })
}
