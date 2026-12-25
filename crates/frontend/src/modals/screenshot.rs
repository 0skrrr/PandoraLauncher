//! One screenshot, big, with buttons for the next one, copying and deleting.

use std::sync::Arc;

use bridge::{handle::BackendHandle, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, notification::NotificationType, v_flex};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog},
    icon::PandoraIcon,
    pages::screenshots_page::{Screenshot, ScreenshotsPage, load_image},
};

/// The biggest side of the picture, in real pixels.
const MAX_SIZE: u32 = 2560;

struct ScreenshotViewer {
    screenshots: Vec<Screenshot>,
    index: usize,
    image: Option<Arc<RenderImage>>,
    error: Option<SharedString>,
    load_task: Task<()>,
    page: WeakEntity<ScreenshotsPage>,
    backend_handle: BackendHandle,
    focus_handle: FocusHandle,
}

pub fn open(
    screenshots: Vec<Screenshot>,
    index: usize,
    page: WeakEntity<ScreenshotsPage>,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        cx.on_release(|view: &mut ScreenshotViewer, cx| {
            if let Some(image) = view.image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut view = ScreenshotViewer {
            screenshots,
            index,
            image: None,
            error: None,
            load_task: Task::ready(()),
            page,
            backend_handle,
            focus_handle: cx.focus_handle(),
        };
        view.show(index, window, cx);
        view
    });
    let focus_handle = view.read(cx).focus_handle.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let shot = view.read(cx).screenshots.get(view.read(cx).index);
        let title = shot.map(|shot| shot.instance_name()).unwrap_or_default();
        dialog
            .w((window.viewport_size().width - px(120.0)).min(px(1400.0)))
            .margin_top(px(40.0))
            .pixel_title(title, cx)
            .child(view.clone())
    });
    window.focus(&focus_handle, cx);
}

impl ScreenshotViewer {
    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.index = index;
        self.error = None;
        let path = self.screenshots[index].path.clone();
        let image = cx.background_spawn(async move { load_image(&path, MAX_SIZE) });
        self.load_task = cx.spawn_in(window, async move |view, cx| {
            let image = image.await;
            _ = view.update_in(cx, |view, window, cx| {
                let (image, error) = match image {
                    Ok(image) => (Some(image), None),
                    Err(err) => (None, Some(err.to_string().into())),
                };
                if let Some(old) = std::mem::replace(&mut view.image, image) {
                    cx.drop_image(old, Some(window));
                }
                view.error = error;
                cx.notify();
            });
        });
        cx.notify();
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let index = if forward {
            self.index + 1
        } else {
            self.index.wrapping_sub(1)
        };
        if index < self.screenshots.len() {
            self.show(index, window, cx);
        }
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.screenshots[self.index].path.clone();
        let bytes = cx.background_spawn(async move { std::fs::read(path) });
        cx.spawn_in(window, async move |view, cx| {
            let bytes = bytes.await;
            _ = view.update_in(cx, |view, window, cx| match bytes {
                Ok(bytes) => {
                    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, bytes)));
                    window.push_notification((NotificationType::Success, t::screenshots::copied()), cx);
                },
                Err(err) => {
                    view.error = Some(err.to_string().into());
                    cx.notify();
                },
            });
        })
        .detach();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shot = self.screenshots[self.index].clone();
        let (channel, result) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteScreenshot {
            id: shot.instance,
            filename: shot.filename,
            channel,
        });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(result) = result.await else { return };
            _ = view.update_in(cx, |view, window, cx| {
                if let Err(error) = result {
                    view.error = Some(error.into());
                    return cx.notify();
                }
                _ = view.page.update(cx, |page, cx| page.remove(&shot.path, cx));
                let Some(deleted) = view.screenshots.iter().position(|other| other.path == shot.path) else {
                    return;
                };
                view.screenshots.remove(deleted);
                if view.screenshots.is_empty() {
                    return window.close_dialog(cx);
                }
                let index = if view.index > deleted {
                    view.index - 1
                } else {
                    view.index
                };
                view.show(index.min(view.screenshots.len() - 1), window, cx);
            });
        })
        .detach();
    }
}

impl Render for ScreenshotViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Closing after the last one was deleted.
        let Some(shot) = self.screenshots.get(self.index) else {
            return v_flex();
        };
        let theme = cx.theme();
        let picture = div()
            .w_full()
            .h(window.viewport_size().height - px(240.0))
            .flex()
            .items_center()
            .justify_center()
            .when_some(self.image.clone(), |this, image| {
                this.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when_some(self.error.clone(), |this, error| this.child(div().text_color(theme.danger).child(error)));
        let path = shot.path.clone();
        let buttons = h_flex()
            .w_full()
            .gap_2()
            .child(
                PxButton::new("previous-screenshot")
                    .icon(PandoraIcon::ChevronLeft)
                    .disabled(self.index == 0)
                    .on_click(cx.listener(|view, _, window, cx| view.step(false, window, cx))),
            )
            .child(
                PxButton::new("next-screenshot")
                    .icon(PandoraIcon::ChevronRight)
                    .disabled(self.index + 1 == self.screenshots.len())
                    .on_click(cx.listener(|view, _, window, cx| view.step(true, window, cx))),
            )
            .child(div().flex_1().min_w_0().truncate().text_color(theme.muted_foreground).child(shot.date()))
            // GPUI can't put pictures on the clipboard on Linux.
            .when(!cfg!(target_os = "linux"), |this| {
                this.child(
                    PxButton::new("copy-screenshot")
                        .icon(PandoraIcon::Copy)
                        .label(t::screenshots::copy())
                        .on_click(cx.listener(|view, _, window, cx| view.copy(window, cx))),
                )
            })
            .child(
                PxButton::new("reveal-screenshot")
                    .icon(PandoraIcon::Folder)
                    .label(t::screenshots::reveal())
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
            )
            .child(
                PxButton::new("delete-screenshot")
                    .ghost()
                    .icon(PandoraIcon::Trash2)
                    .on_click(cx.listener(|view, _, window, cx| view.delete(window, cx))),
            );
        v_flex()
            .w_full()
            .gap_3()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| match event.keystroke.key.as_str() {
                "left" => view.step(false, window, cx),
                "right" => view.step(true, window, cx),
                _ => {},
            }))
            .child(picture)
            .child(buttons)
    }
}
