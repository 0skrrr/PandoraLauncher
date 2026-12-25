//! The skin editor: a skin made of layers, which skin parts such as a hat can be put on.
//! What's open in it is kept until another skin is opened, also when Pandora is closed.

use std::{path::PathBuf, sync::Arc, time::Duration};

use bridge::skin_parts::SavedSkin;
use gpui::{prelude::*, *};
use gpui_component::{WindowExt, h_flex, v_flex};
use image::RgbaImage;
use schema::{minecraft_profile::SkinVariant, unique_bytes::UniqueBytes};
use serde::{Deserialize, Serialize};

use crate::{
    FrontendDirectories,
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog},
    interface_config::{try_read_json, write_safe},
    ui::PageType,
};

pub mod color;
pub mod document;
pub mod texture;

use color::Color;
use document::{Document, DraftDocument};

const MAX_RECENT: usize = 9;

/// What's open in the editor.
pub struct Session {
    pub document: Document,
    /// The file in the library it was saved to. The skin it was made from stays as it is.
    file: Option<Arc<str>>,
    /// The revision of the document that's in the library.
    saved: Option<u64>,
    /// The colours that were used last.
    pub recent: Vec<Color>,
    draft_task: Option<Task<()>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Draft {
    document: DraftDocument,
    file: Option<Arc<str>>,
    changed: bool,
    recent: Vec<Color>,
}

#[derive(Default)]
struct SkinEditor {
    session: Option<Entity<Session>>,
    /// Saved, but not shown on the Skins page yet.
    to_show: Option<UniqueBytes>,
}

impl Global for SkinEditor {}

fn draft_path(cx: &App) -> PathBuf {
    cx.global::<FrontendDirectories>().root_folder.join("skin_editor.json")
}

/// What's open now, or was when Pandora was closed.
pub fn session(cx: &mut App) -> Entity<Session> {
    if let Some(session) = &cx.default_global::<SkinEditor>().session {
        return session.clone();
    }
    let draft: Draft = try_read_json(&draft_path(cx));
    let document = Document::from_draft(&draft.document);
    let session = cx.new(|cx| {
        cx.on_app_quit(|session: &mut Session, cx| {
            if session.draft_task.take().is_some() {
                _ = write_safe(&draft_path(cx), &session.draft());
            }
            async {}
        })
        .detach();
        let changed = document.is_some() && draft.changed;
        let document = document
            .unwrap_or_else(|| Document::new(t::skin_editor::layer_skin().into(), texture::blank(false), false));
        Session {
            saved: (!changed).then(|| document.revision()),
            document,
            file: draft.file,
            recent: draft.recent,
            draft_task: None,
        }
    });
    cx.default_global::<SkinEditor>().session = Some(session.clone());
    session
}

impl Session {
    fn draft(&self) -> Vec<u8> {
        let draft = Draft {
            document: self.document.save_draft(),
            file: self.file.clone(),
            changed: self.is_changed(),
            recent: self.recent.clone(),
        };
        serde_json::to_vec(&draft).unwrap_or_default()
    }

    /// Changes the document. It's written to disk a bit later.
    pub fn change<R>(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Document) -> R) -> R {
        let revision = self.document.revision();
        let result = change(&mut self.document);
        if self.document.revision() != revision {
            self.keep_draft(cx);
        }
        cx.notify();
        result
    }

    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        if self.draft_task.is_some() {
            return;
        }
        self.draft_task = Some(cx.spawn(async move |session, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let Ok((path, draft)) = session.update(cx, |session, cx| {
                session.draft_task = None;
                (draft_path(cx), session.draft())
            }) else {
                return;
            };
            // This task was dropped just now, so it can't wait for it.
            cx.background_spawn(async move {
                if let Err(err) = write_safe(&path, &draft) {
                    log::error!("Can't keep what's in the skin editor: {err}");
                }
            })
            .detach();
        }));
    }

    pub fn use_color(&mut self, color: Color) {
        self.recent.retain(|recent| *recent != color);
        self.recent.insert(0, color);
        self.recent.truncate(MAX_RECENT);
    }

    /// Whether there's something that isn't in the library.
    pub fn is_changed(&self) -> bool {
        self.saved != Some(self.document.revision())
    }

    pub fn file(&self) -> Option<Arc<str>> {
        self.file.clone()
    }

    pub fn was_saved(&mut self, revision: u64, saved: &SavedSkin, cx: &mut Context<Self>) {
        self.saved = Some(revision);
        self.file = Some(saved.file.clone());
        self.keep_draft(cx);
        cx.default_global::<SkinEditor>().to_show = Some(saved.skin.clone());
        cx.notify();
    }
}

/// The skin that was saved last, for the Skins page to show it once.
pub fn take_saved(cx: &mut App) -> Option<UniqueBytes> {
    cx.default_global::<SkinEditor>().to_show.take()
}

/// Opens a copy of a skin in the editor.
pub fn edit(skin: &UniqueBytes, variant: SkinVariant, window: &mut Window, cx: &mut App) {
    if let Some(image) = texture::read(skin) {
        open(image, texture::is_slim(variant), window, cx);
    }
}

pub fn edit_new(window: &mut Window, cx: &mut App) {
    open(texture::blank(false), false, window, cx);
}

fn open(image: RgbaImage, slim: bool, window: &mut Window, cx: &mut App) {
    let session = session(cx);
    if !session.read(cx).is_changed() {
        start(image, slim, window, cx);
        return;
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        let image = image.clone();
        let buttons = h_flex()
            .justify_end()
            .gap_2()
            .child(PxButton::new("discard-skin").danger().label(t::skin_editor::discard()).on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    start(image.clone(), slim, window, cx);
                },
            ))
            .child(PxButton::new("keep-editing").primary().label(t::skin_editor::keep_editing()).on_click(
                |_, window, cx| {
                    window.close_dialog(cx);
                    show_page(window, cx);
                },
            ));
        dialog
            .pixel_title(t::skin_editor::unsaved(), cx)
            .child(v_flex().gap_4().child(t::skin_editor::unsaved_about()).child(buttons))
    });
}

fn start(image: RgbaImage, slim: bool, window: &mut Window, cx: &mut App) {
    session(cx).update(cx, |session, cx| {
        session.document = Document::new(t::skin_editor::layer_skin().into(), image, slim);
        session.file = None;
        session.saved = Some(session.document.revision());
        session.keep_draft(cx);
        cx.notify();
    });
    show_page(window, cx);
}

fn show_page(window: &mut Window, cx: &mut App) {
    crate::root::switch_page(PageType::SkinEditor, &[PageType::Library, PageType::Skins], window, cx);
}
