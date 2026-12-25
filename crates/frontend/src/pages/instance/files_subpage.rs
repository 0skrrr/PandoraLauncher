//! The files of an instance: a list of the folder you're in, and an editor for text files.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{handle::BackendHandle, instance::InstanceID, message::MessageToBackend, safe_path::SafePath};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    scroll::Scrollbar,
    v_flex,
};
use rustc_hash::FxHashMap;

use crate::{
    component::{pixel::token_color, pixel_button::PxButton, pixel_field::PixelField},
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
    theme_file::ThemeExtras,
};

/// Bigger files are opened in another app.
const MAX_TEXT_SIZE: u64 = 1_000_000;
const MAX_FOUND: usize = 500;

/// Changes that weren't saved, by path. They stay until Pandora closes.
#[derive(Default)]
struct Drafts(FxHashMap<PathBuf, Text>);

impl Global for Drafts {}

#[derive(Clone)]
struct Text {
    /// What is in the file.
    saved: String,
    /// What is in the editor. Its lines end with `\n`, also when the file uses `\r\n`.
    edited: String,
}

struct Entry {
    /// Relative to `.minecraft`.
    path: PathBuf,
    is_folder: bool,
    size: u64,
}

struct OpenFile {
    path: PathBuf,
    /// The text in the file, or `None` if Pandora can't show it.
    saved: Option<String>,
    changed: bool,
    /// The file as it was when it was opened is in Recently deleted.
    kept_old: bool,
    saving: bool,
}

pub struct InstanceFilesSubpage {
    instance: InstanceID,
    root: Arc<Path>,
    backend_handle: BackendHandle,
    /// The folder that is shown, relative to `root`.
    folder: PathBuf,
    entries: Vec<Entry>,
    list_task: Task<()>,
    search: Entity<InputState>,
    open: Option<OpenFile>,
    open_task: Task<()>,
    editor: Entity<EditorState>,
    error: Option<SharedString>,
    scroll_handle: UniformListScrollHandle,
}

impl InstanceFilesSubpage {
    pub fn new(
        instance: &Entity<InstanceEntry>,
        backend_handle: BackendHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t::common::search()));
        cx.subscribe(&search, |page, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                page.list(cx);
            }
        })
        .detach();
        let editor = cx.new(|cx| EditorState::new(window, cx));
        cx.subscribe(&editor, |page, editor, event: &InputEvent, cx| {
            if let InputEvent::Change = event
                && let Some(open) = &mut page.open
                && let Some(saved) = &open.saved
            {
                open.changed = is_changed(saved, &editor.read(cx).value());
                cx.notify();
            }
        })
        .detach();
        cx.on_release(|page, cx| page.keep_draft(cx)).detach();

        let instance = instance.read(cx);
        let mut page = Self {
            instance: instance.id,
            root: instance.dot_minecraft_folder.clone(),
            backend_handle,
            folder: PathBuf::new(),
            entries: Vec::new(),
            list_task: Task::ready(()),
            search,
            open: None,
            open_task: Task::ready(()),
            editor,
            error: None,
            scroll_handle: UniformListScrollHandle::new(),
        };
        page.list(cx);
        page
    }

    /// Reads the folder, or looks for files in it and the folders inside it.
    fn list(&mut self, cx: &mut Context<Self>) {
        let (root, folder) = (self.root.clone(), self.folder.clone());
        let search = self.search.read(cx).value().trim().to_lowercase();
        let entries = cx.background_spawn(async move {
            if search.is_empty() {
                list(&root, &folder)
            } else {
                find(&root, folder, &search)
            }
        });
        self.list_task = cx.spawn(async move |page, cx| {
            let entries = entries.await;
            _ = page.update(cx, |page, cx| {
                page.entries = entries;
                cx.notify();
            });
        });
    }

    fn go_to(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.folder = folder;
        self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
        self.search.update(cx, |search, cx| search.set_value("", window, cx));
        self.list(cx);
    }

    fn keep_draft(&mut self, cx: &mut App) {
        let Some(OpenFile {
            path,
            saved: Some(saved),
            changed,
            ..
        }) = &self.open
        else {
            return;
        };
        let path = self.root.join(path);
        let draft = changed.then(|| Text {
            saved: saved.clone(),
            edited: self.editor.read(cx).value().to_string(),
        });
        let drafts = &mut cx.default_global::<Drafts>().0;
        match draft {
            Some(draft) => drafts.insert(path, draft),
            None => drafts.remove(&path),
        };
    }

    fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|open| open.path == path && open.changed) {
            return;
        }
        self.keep_draft(cx);
        let full_path = self.root.join(&path);
        let draft = cx.default_global::<Drafts>().0.get(&full_path).cloned();
        let text = cx.background_spawn(async move {
            draft.or_else(|| {
                read_text(&full_path).map(|saved| Text {
                    edited: saved.replace("\r\n", "\n"),
                    saved,
                })
            })
        });
        self.open_task = cx.spawn_in(window, async move |page, cx| {
            let text = text.await;
            _ = page.update_in(cx, |page, window, cx| {
                // What was typed while the file was being read.
                page.keep_draft(cx);
                page.error = None;
                let (saved, edited) = text.map(|text| (text.saved, text.edited)).unzip();
                let changed = saved
                    .as_ref()
                    .zip(edited.as_ref())
                    .is_some_and(|(saved, edited)| is_changed(saved, edited));
                page.open = Some(OpenFile {
                    path,
                    saved,
                    changed,
                    kept_old: false,
                    saving: false,
                });
                page.editor.update(cx, |editor, cx| {
                    editor.set_value(edited.unwrap_or_default(), window, cx);
                    editor.set_scroll_offset(Point::default(), cx);
                });
                cx.notify();
            });
        });
    }

    /// Goes back to what is in the file now.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        open.changed = false;
        let path = open.path.clone();
        self.open(path, window, cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(OpenFile {
            path,
            saved: Some(old),
            changed: true,
            kept_old,
            saving,
        }) = &mut self.open
        else {
            return;
        };
        // Until the first save is done, a second one would find a file that has changed.
        if *saving {
            return;
        }
        let Some(safe_path) = SafePath::from_std_path(path) else {
            self.error = Some(t::files::bad_name().into());
            return cx.notify();
        };
        *saving = true;
        let (path, old, full_path) = (path.clone(), old.clone(), self.root.join(&*path));
        let new = with_line_ends_of(&old, &self.editor.read(cx).value());
        let (channel, result) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::SaveInstanceFile {
            id: self.instance,
            path: safe_path,
            old,
            new: new.clone(),
            keep_old: !*kept_old,
            channel,
        });
        cx.spawn(async move |page, cx| {
            let Ok(result) = result.await else { return };
            if result.is_ok() {
                // The page can show another file by now, or be gone.
                cx.update(|cx| {
                    let drafts = &mut cx.default_global::<Drafts>().0;
                    if let Some(draft) = drafts.get_mut(&full_path) {
                        draft.saved = new.clone();
                        if !is_changed(&draft.saved, &draft.edited) {
                            drafts.remove(&full_path);
                        }
                    }
                });
            }
            _ = page.update(cx, |page, cx| {
                let Some(open) = page.open.as_mut().filter(|open| open.path == path) else {
                    return;
                };
                open.saving = false;
                match result {
                    Ok(()) => {
                        open.changed = is_changed(&new, &page.editor.read(cx).value());
                        open.saved = Some(new);
                        open.kept_old = true;
                        page.error = None;
                    },
                    Err(error) => page.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.open.as_ref().map(|open| open.path.clone()) else {
            return;
        };
        let Some(safe_path) = SafePath::from_std_path(&path) else {
            self.error = Some(t::files::bad_name().into());
            return cx.notify();
        };
        let (channel, result) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::DeleteInstanceFile {
            id: self.instance,
            path: safe_path,
            channel,
        });
        cx.spawn(async move |page, cx| {
            let Ok(result) = result.await else { return };
            _ = page.update(cx, |page, cx| {
                match result {
                    Ok(()) => {
                        cx.default_global::<Drafts>().0.remove(&page.root.join(&path));
                        page.open.take_if(|open| open.path == path);
                        page.list(cx);
                    },
                    Err(error) => page.error = Some(error.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rows(&mut self, rows: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let hover = token_color("bg-hover", cx).unwrap_or(theme.list_hover);
        let active = token_color("bg-active", cx).unwrap_or(theme.list_active);
        rows.filter_map(|index| {
            let entry = self.entries.get(index)?;
            let is_open = self.open.as_ref().is_some_and(|open| open.path == entry.path);
            // Found files are shown with the folder they're in.
            let name = entry
                .path
                .strip_prefix(&self.folder)
                .unwrap_or(&entry.path)
                .to_string_lossy()
                .into_owned();
            let (path, is_folder) = (entry.path.clone(), entry.is_folder);
            Some(
                h_flex()
                    .id(index)
                    .w_full()
                    .h_8()
                    .px_2()
                    .gap_2()
                    .cursor_pointer()
                    .when(is_open, |this| this.bg(active))
                    .hover(move |this| this.bg(hover))
                    .child(
                        Icon::new(if is_folder {
                            PandoraIcon::Folder
                        } else {
                            PandoraIcon::File
                        })
                        .flex_none()
                        .text_color(muted),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .when(!is_folder, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_sm()
                                .text_color(muted)
                                .child(crate::modals::world::format_size(entry.size)),
                        )
                    })
                    .on_click(cx.listener(move |page, _, window, cx| {
                        if is_folder {
                            page.go_to(path.clone(), window, cx)
                        } else {
                            page.open(path.clone(), window, cx)
                        }
                    })),
            )
        })
        .collect()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let folder = Path::new(".minecraft")
            .join(&self.folder)
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join(" / ");
        let full_path = self.root.join(&self.folder);
        v_flex()
            .w(relative(0.36))
            .flex_none()
            .h_full()
            .gap_2()
            .child(Input::new(&self.search).pixel_field(cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        PxButton::new("folder-up")
                            .ghost()
                            .icon(PandoraIcon::ArrowUp)
                            .disabled(self.folder.as_os_str().is_empty())
                            .on_click(cx.listener(|page, _, window, cx| {
                                let parent = page.folder.parent().map(Path::to_path_buf).unwrap_or_default();
                                page.go_to(parent, window, cx);
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_color(muted).child(folder))
                    .child(
                        PxButton::new("open-folder")
                            .ghost()
                            .icon(PandoraIcon::FolderOpen)
                            .on_click(move |_, window, cx| crate::open_folder(&full_path, window, cx)),
                    ),
            )
            .child(
                framed(cx)
                    .flex_1()
                    .min_h_0()
                    .when(self.entries.is_empty(), |this| {
                        this.child(div().p_3().text_color(muted).child(t::files::nothing()))
                    })
                    .child(
                        uniform_list("files", self.entries.len(), cx.processor(Self::render_rows))
                            .size_full()
                            .track_scroll(&self.scroll_handle),
                    )
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            )
    }

    fn render_open(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let side = v_flex().flex_1().min_w_0().h_full().gap_2();
        let Some(open) = &self.open else {
            return side.child(framed(cx).size_full().p_3().text_color(muted).child(t::files::choose()));
        };
        let full_path = self.root.join(&open.path);
        let buttons = h_flex()
            .w_full()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(open.path.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            )
            .when(open.changed, |this| {
                this.child(
                    PxButton::new("discard-changes")
                        .ghost()
                        .label(t::files::discard())
                        .on_click(cx.listener(|page, _, window, cx| page.discard(window, cx))),
                )
                .child(
                    PxButton::new("save-file")
                        .label(t::files::save())
                        .on_click(cx.listener(|page, _, _, cx| page.save(cx))),
                )
            })
            .child(PxButton::new("open-in-app").ghost().icon(PandoraIcon::ExternalLink).on_click(cx.listener(
                move |page, _, _, cx| {
                    if let Err(error) = open::that_detached(&full_path) {
                        page.error = Some(error.to_string().into());
                        cx.notify();
                    }
                },
            )))
            .child(
                PxButton::new("delete-file")
                    .ghost()
                    .icon(PandoraIcon::Trash2)
                    .on_click(cx.listener(|page, _, _, cx| page.delete(cx))),
            );
        let content = framed(cx).flex_1().min_h_0();
        side.child(buttons)
            .children(self.error.clone().map(|error| div().text_color(danger).child(error)))
            .child(if open.saved.is_some() {
                content.child(Editor::new(&self.editor).appearance(false).bordered(false).h(relative(1.0)))
            } else {
                content.p_3().text_color(muted).child(t::files::not_text())
            })
    }
}

impl Render for InstanceFilesSubpage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .p_4()
            .gap_4()
            .items_start()
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.secondary() && event.keystroke.key == "s" {
                    page.save(cx);
                }
            }))
            .child(self.render_list(cx))
            .child(self.render_open(cx))
    }
}

fn framed(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .relative()
        .overflow_hidden()
        .border(px(ThemeExtras::get(cx).border_width))
        .rounded(theme.radius)
        .border_color(token_color("border", cx).unwrap_or(theme.border))
}

fn entries_of(root: &Path, folder: &Path) -> Vec<Entry> {
    std::fs::read_dir(root.join(folder))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let metadata = std::fs::metadata(entry.path()).ok()?;
            Some(Entry {
                path: folder.join(entry.file_name()),
                is_folder: metadata.is_dir(),
                size: metadata.len(),
            })
        })
        .collect()
}

fn list(root: &Path, folder: &Path) -> Vec<Entry> {
    let mut entries = entries_of(root, folder);
    entries.sort_by_cached_key(|entry| (!entry.is_folder, entry.path.to_string_lossy().to_lowercase()));
    entries
}

/// Files and folders with `search` in their name, the least deep ones first.
fn find(root: &Path, folder: PathBuf, search: &str) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut folders = std::collections::VecDeque::from([folder]);
    while let Some(folder) = folders.pop_front() {
        for entry in list(root, &folder) {
            // A link can lead back to a folder above it.
            if entry.is_folder && !root.join(&entry.path).is_symlink() {
                folders.push_back(entry.path.clone());
            }
            if entry
                .path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().to_lowercase().contains(search))
            {
                found.push(entry);
                if found.len() == MAX_FOUND {
                    return found;
                }
            }
        }
    }
    found
}

/// `None` if it's too big or not text.
fn read_text(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > MAX_TEXT_SIZE {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok().filter(|text| !text.contains('\0'))
}

/// Whether the text in the editor is another text than the one in the file. Some files use both kinds
/// of line ends, which the editor doesn't keep, but that isn't a change of the user.
fn is_changed(saved: &str, edited: &str) -> bool {
    saved.replace("\r\n", "\n") != edited.replace("\r\n", "\n")
}

/// `text` with the line ends that `original` has.
fn with_line_ends_of(original: &str, text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    if original.contains("\r\n") {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::{Path, PathBuf, find, is_changed, list, read_text, with_line_ends_of};

    #[test]
    fn keeps_line_ends() {
        assert_eq!(with_line_ends_of("a\r\nb", "a\nc\n"), "a\r\nc\r\n");
        assert_eq!(with_line_ends_of("a\nb", "a\nc"), "a\nc");
        assert!(!is_changed("a\r\nb\nc", "a\nb\nc"));
        assert!(is_changed("a\r\nb\nc", "a\nb"));
    }

    #[test]
    fn lists_and_finds() {
        let root = std::env::temp_dir().join(format!("pandora-files-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config/sodium")).unwrap();
        for file in [
            "options.txt",
            "Servers.dat",
            "config/sodium.json",
            "config/sodium/mixins.txt",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::fs::write(root.join("binary"), [0, 1, 255]).unwrap();
        let paths = |entries: Vec<super::Entry>| {
            entries
                .into_iter()
                .map(|entry| entry.path.to_string_lossy().replace('\\', "/"))
                .collect::<Vec<_>>()
        };
        let listed = paths(list(&root, Path::new("")));
        let found = paths(find(&root, PathBuf::new(), "sodium"));
        let texts = (read_text(&root.join("options.txt")), read_text(&root.join("binary")));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(listed, ["config", "binary", "options.txt", "Servers.dat"]);
        assert_eq!(found, ["config/sodium", "config/sodium.json"]);
        assert_eq!(texts, (Some("x".into()), None));
    }
}
