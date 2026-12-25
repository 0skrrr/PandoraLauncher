//! Choosing which of the synced files and folders one instance shares with the others.

use std::sync::Arc;

use bridge::{handle::BackendHandle, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, Icon, WindowExt, h_flex, v_flex};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_toggle::PxToggle},
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
};

struct InstanceSync {
    instance: Entity<InstanceEntry>,
    backend_handle: BackendHandle,
    /// What is synced between instances, and whether it's a file.
    targets: Vec<(Arc<str>, bool)>,
}

pub fn button(instance: Entity<InstanceEntry>, backend_handle: BackendHandle, all_off: bool) -> PxButton {
    PxButton::new("choose-syncs")
        .label(t::instance_sync::choose())
        .disabled(all_off)
        .on_click(move |_, window, cx| {
            let (instance, backend_handle) = (instance.clone(), backend_handle.clone());
            let (channel, state) = tokio::sync::oneshot::channel();
            backend_handle.send(MessageToBackend::GetSyncState { channel });
            window
                .spawn(cx, async move |cx| {
                    let Ok(state) = state.await else { return };
                    let targets = state
                        .targets
                        .into_iter()
                        .filter(|(_, target)| target.enabled)
                        .map(|(name, target)| (name, target.is_file))
                        .collect();
                    _ = cx.update(|window, cx| {
                        let view = cx.new(|cx| {
                            cx.observe(&instance, |_, _, cx| cx.notify()).detach();
                            InstanceSync {
                                instance,
                                backend_handle,
                                targets,
                            }
                        });
                        window.open_dialog(cx, move |dialog, _, cx| {
                            dialog
                                .pixel_title(t::instance_sync::title(), cx)
                                .line_height(rems(1.25))
                                .child(view.clone())
                        });
                    });
                })
                .detach();
        })
}

impl Render for InstanceSync {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        if self.targets.is_empty() {
            return v_flex().child(t::instance_sync::nothing());
        }
        let instance = self.instance.read(cx);
        let id = instance.id;
        let rows = self.targets.iter().map(|(target, is_file)| {
            let (backend_handle, name) = (self.backend_handle.clone(), target.clone());
            h_flex()
                .gap_2()
                .child(
                    Icon::new(if *is_file {
                        PandoraIcon::File
                    } else {
                        PandoraIcon::Folder
                    })
                    .text_color(muted),
                )
                .child(div().flex_1().child(SharedString::from(target.clone())))
                .child(
                    PxToggle::new(SharedString::from(target.clone()))
                        .checked(instance.configuration.syncs(target))
                        .on_click(move |on, _, _| {
                            backend_handle.send(MessageToBackend::SetInstanceSync {
                                id,
                                target: name.clone(),
                                on: *on,
                            });
                        }),
                )
        });
        v_flex()
            .gap_3()
            .child(div().text_color(muted).child(t::instance_sync::about()))
            .children(rows)
    }
}
