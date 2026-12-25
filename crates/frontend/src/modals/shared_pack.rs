//! Sharing an instance with others, and following an instance that someone shared.

use std::path::{Path, PathBuf};

use bridge::{
    handle::BackendHandle, instance::InstanceID, message::MessageToBackend, modal_action::ModalAction,
    shared_pack::SharedPack,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField},
    labelled,
    modals::generic::show_modal,
};

struct Follow {
    source: Entity<InputState>,
    backend_handle: BackendHandle,
}

/// Asks for a shared pack and makes an instance that follows it.
pub fn follow(backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let source = cx.new(|cx| InputState::new(window, cx).placeholder("https://"));
    let view = cx.new(|cx| {
        cx.subscribe(&source, |_, _, _: &InputEvent, cx| cx.notify()).detach();
        Follow {
            source: source.clone(),
            backend_handle,
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::shared_pack::follow_title(), cx)
            .line_height(rems(1.25))
            .child(view.clone())
    });
    source.update(cx, |source, cx| source.focus(window, cx));
}

impl Render for Follow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.source.read(cx).value().trim().is_empty();
        v_flex()
            .w_full()
            .gap_4()
            .child(t::shared_pack::follow_about())
            .child(labelled(
                t::shared_pack::source(),
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.source).pixel_field(cx)))
                    .child(
                        PxButton::new("choose-pack")
                            .label(t::shared_pack::choose_file())
                            .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                    ),
            ))
            .child(div().text_color(cx.theme().muted_foreground).child(t::shared_pack::trust()))
            .child(
                h_flex().justify_end().child(
                    PxButton::new("follow-pack")
                        .primary()
                        .label(t::shared_pack::follow())
                        .disabled(is_empty)
                        .on_click(cx.listener(|view, _, window, cx| {
                            let modal_action = ModalAction::default();
                            let source = view.source.read(cx).value().as_str().into();
                            view.backend_handle.send(MessageToBackend::FollowSharedPack {
                                source,
                                modal_action: modal_action.clone(),
                            });
                            window.close_dialog(cx);
                            show_modal(
                                window,
                                cx,
                                t::shared_pack::follow_title().into(),
                                t::shared_pack::follow_error().into(),
                                modal_action,
                            );
                        })),
                ),
            )
    }
}

impl Follow {
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            _ = view.update_in(cx, |view, window, cx| {
                view.source
                    .update(cx, |source, cx| source.set_value(path.to_string_lossy().into_owned(), window, cx));
            });
        })
        .detach();
    }
}

struct Share {
    id: InstanceID,
    name: SharedString,
    shared: SharedPack,
    backend_handle: BackendHandle,
}

/// Shows how the instance is shared.
pub fn open(id: InstanceID, name: SharedString, backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let (channel, shared) = tokio::sync::oneshot::channel();
    backend_handle.send(MessageToBackend::LoadSharedPack { id, channel });
    window
        .spawn(cx, async move |cx| {
            let Ok(shared) = shared.await else { return };
            _ = cx.update(|window, cx| {
                let title = if shared.follows.is_some() {
                    t::shared_pack::title()
                } else {
                    t::shared_pack::button()
                };
                let view = cx.new(|_| Share {
                    id,
                    name,
                    shared,
                    backend_handle,
                });
                window.open_dialog(cx, move |dialog, _, cx| {
                    dialog.pixel_title(title, cx).line_height(rems(1.25)).child(view.clone())
                });
            });
        })
        .detach();
}

impl Share {
    /// Asks where to save the pack.
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user_dirs = directories::UserDirs::new();
        let folder = self
            .shared
            .shared_to
            .as_deref()
            .and_then(Path::parent)
            .or(user_dirs.as_ref().and_then(directories::UserDirs::desktop_dir))
            .unwrap_or(Path::new("."));
        let picked = cx.prompt_for_new_path(folder, Some(&format!("{}.mrpack", self.name)));
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(mut path))) = picked.await else { return };
            if path.extension().is_none_or(|extension| extension != "mrpack") {
                path.add_extension("mrpack");
            }
            _ = view.update_in(cx, |view, window, cx| view.save(path, window, cx));
        })
        .detach();
    }

    fn save(&self, to: PathBuf, window: &mut Window, cx: &mut App) {
        let modal_action = ModalAction::default();
        self.backend_handle.send(MessageToBackend::ShareInstance {
            id: self.id,
            to,
            modal_action: modal_action.clone(),
        });
        window.close_dialog(cx);
        show_modal(
            window,
            cx,
            t::shared_pack::saving().into(),
            t::shared_pack::save_error().into(),
            modal_action,
        );
    }

    fn update(&self, window: &mut Window, cx: &mut App) {
        let modal_action = ModalAction::default();
        self.backend_handle.send(MessageToBackend::UpdateSharedPack {
            id: self.id,
            modal_action: modal_action.clone(),
        });
        window.close_dialog(cx);
        show_modal(
            window,
            cx,
            t::shared_pack::checking().into(),
            t::shared_pack::check_error().into(),
            modal_action,
        );
    }

    fn unfollow(&mut self, cx: &mut Context<Self>) {
        self.backend_handle.send(MessageToBackend::UnfollowSharedPack { id: self.id });
        self.shared.follows = None;
        cx.notify();
    }
}

impl Render for Share {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let place = |label: &'static str, place: String| labelled(label, div().w_full().text_color(muted).child(place));
        let content = v_flex().w_full().gap_4();
        let buttons = h_flex().justify_end().gap_2();

        if let Some(source) = &self.shared.follows {
            return content
                .child(t::shared_pack::following())
                .child(place(t::shared_pack::source(), source.to_string()))
                .child(
                    buttons
                        .child(
                            PxButton::new("unfollow")
                                .label(t::shared_pack::unfollow())
                                .on_click(cx.listener(|view, _, _, cx| view.unfollow(cx))),
                        )
                        .child(
                            PxButton::new("update")
                                .primary()
                                .label(t::shared_pack::check())
                                .on_click(cx.listener(|view, _, window, cx| view.update(window, cx))),
                        ),
                );
        }

        let content = content
            .child(t::shared_pack::about())
            .child(div().text_color(muted).child(t::shared_pack::not_shared()));
        match self.shared.shared_to.clone() {
            Some(to) => content.child(place(t::shared_pack::saved_to(), to.to_string_lossy().into_owned())).child(
                buttons
                    .child(
                        PxButton::new("elsewhere")
                            .label(t::shared_pack::elsewhere())
                            .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                    )
                    .child(
                        PxButton::new("save-again")
                            .primary()
                            .label(t::shared_pack::save_again())
                            .on_click(cx.listener(move |view, _, window, cx| view.save(to.clone(), window, cx))),
                    ),
            ),
            None => content.child(
                buttons.child(
                    PxButton::new("save")
                        .primary()
                        .label(t::shared_pack::save())
                        .on_click(cx.listener(|view, _, window, cx| view.choose(window, cx))),
                ),
            ),
        }
    }
}
