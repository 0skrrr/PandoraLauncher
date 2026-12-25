//! Shows how much space downloads that nothing uses take, and deletes them.

use bridge::{
    handle::BackendHandle,
    message::MessageToBackend,
    unused_files::{UnusedFiles, UnusedKind},
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, notification::NotificationType, spinner::Spinner, v_flex};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_toggle::PxToggle},
    modals::world::format_size,
};

struct CleanUp {
    backend_handle: BackendHandle,
    /// `None` while Pandora is looking.
    found: Option<UnusedFiles>,
    keep: Vec<UnusedKind>,
    deleting: bool,
    _task: Task<()>,
}

pub fn open(backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let (channel, found) = tokio::sync::oneshot::channel();
    backend_handle.send(MessageToBackend::FindUnusedFiles { channel });
    let view = cx.new(|cx| CleanUp {
        backend_handle,
        found: None,
        keep: Vec::new(),
        deleting: false,
        _task: cx.spawn(async move |view, cx| {
            let found = found.await.unwrap_or_default();
            _ = view.update(cx, |view: &mut CleanUp, cx| {
                view.found = Some(found);
                cx.notify();
            });
        }),
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::unused_files::title(), cx)
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

impl CleanUp {
    fn delete(&mut self, kinds: Vec<UnusedKind>, window: &mut Window, cx: &mut Context<Self>) {
        let (channel, deleted) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteUnusedFiles { kinds, channel });
        self.deleting = true;
        cx.notify();
        self._task = cx.spawn_in(window, async move |view, cx| {
            let deleted = deleted.await.ok().flatten();
            _ = view.update_in(cx, |view, window, cx| {
                view.deleting = false;
                cx.notify();
                if let Some(deleted) = deleted {
                    window.close_dialog(cx);
                    window.push_notification(
                        (NotificationType::Success, t::unused_files::deleted(&format_size(deleted))),
                        cx,
                    );
                }
            });
        });
    }
}

impl Render for CleanUp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(found) = &self.found else {
            return v_flex().child(h_flex().gap_2().child(Spinner::new()).child(t::unused_files::looking()));
        };
        let mut content = v_flex().w_full().gap_4();
        if found.sizes.is_empty() {
            content = content.child(t::unused_files::nothing());
        } else {
            content = content.child(t::unused_files::intro());
        }

        let rows = found.sizes.iter().enumerate().map(|(index, (kind, size))| {
            let kind = *kind;
            let (name, description) = describe(kind);
            h_flex()
                .gap_4()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(name)
                        .child(div().text_sm().text_color(muted).child(description)),
                )
                .child(format_size(*size))
                .child(
                    PxToggle::new(("unused", index))
                        .checked(!self.keep.contains(&kind))
                        .disabled(self.deleting)
                        .on_click(cx.listener(move |view, delete, _, cx| {
                            view.keep.retain(|keep| *keep != kind);
                            if !delete {
                                view.keep.push(kind);
                            }
                            cx.notify();
                        })),
                )
        });
        content = content.children(rows);
        if found.versions_unknown {
            content = content.child(div().text_color(muted).child(t::unused_files::versions_unknown()));
        }

        let chosen: Vec<_> = found.sizes.iter().filter(|(kind, _)| !self.keep.contains(kind)).copied().collect();
        let total = chosen.iter().map(|(_, size)| size).sum();
        content.when(!found.sizes.is_empty(), |this| {
            this.child(
                h_flex().justify_end().child(
                    PxButton::new("delete-unused")
                        .danger()
                        .disabled(chosen.is_empty() || self.deleting)
                        .label(if self.deleting {
                            t::unused_files::deleting().into()
                        } else {
                            SharedString::from(t::unused_files::delete(&format_size(total)))
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.delete(chosen.iter().map(|(kind, _)| *kind).collect(), window, cx);
                        })),
                ),
            )
        })
    }
}

fn describe(kind: UnusedKind) -> (&'static str, &'static str) {
    match kind {
        UnusedKind::Downloads => (t::unused_files::downloads(), t::unused_files::downloads_about()),
        UnusedKind::Game => (t::unused_files::game(), t::unused_files::game_about()),
        UnusedKind::Java => (t::unused_files::java(), t::unused_files::java_about()),
        UnusedKind::Temporary => (t::unused_files::temporary(), t::unused_files::temporary_about()),
    }
}
