//! The content of an instance as text, and adding what is in such a list.

use bridge::{
    handle::BackendHandle,
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{InstanceContentSummary, InstanceID},
    message::MessageToBackend,
    mod_list::{FoundList, ListedState},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt, h_flex,
    input::{Textarea, TextareaState},
    spinner::Spinner,
    v_flex,
};
use schema::{
    content::{ContentInstallReason, ContentSource},
    loader::Loader,
};
use ustr::Ustr;

use crate::component::{
    pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField, pixel_toggle::PxToggle,
};

/// One line for each file, with a link if it's on Modrinth or CurseForge. `kind` is what Modrinth
/// calls it in links.
pub fn to_text(title: &str, kind: &str, content: &[InstanceContentSummary]) -> String {
    let mut text = format!("# {title}\n");
    for (name, summary) in by_name(content) {
        text += &format!("- {name} {} ", summary.content_summary.version_str);
        text += &link(kind, summary).unwrap_or_else(|| format!("({})", summary.filename.trim_end_matches(".disabled")));
        text += if summary.enabled { "\n" } else { " (off)\n" };
    }
    text
}

/// Like [`to_text`], for a spreadsheet.
pub fn to_csv(kind: &str, content: &[InstanceContentSummary]) -> String {
    let mut csv = String::from("name,version,file,on,link\n");
    for (name, summary) in by_name(content) {
        let fields = [
            name,
            &summary.content_summary.version_str,
            summary.filename.trim_end_matches(".disabled"),
            if summary.enabled { "yes" } else { "no" },
            &link(kind, summary).unwrap_or_default(),
        ];
        csv += &fields.map(csv_field).join(",");
        csv.push('\n');
    }
    csv
}

fn csv_field(text: &str) -> String {
    // One mod is one line, so that Add from a list can read it.
    let text = text.replace(['\r', '\n'], " ");
    if text.contains(['"', ',']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn by_name(content: &[InstanceContentSummary]) -> Vec<(&str, &InstanceContentSummary)> {
    let mut content: Vec<_> = content
        .iter()
        .filter(|summary| !summary.other_version)
        .map(|summary| (&**summary.content_summary.name.as_ref().unwrap_or(&summary.filename), summary))
        .collect();
    content.sort_by_key(|(name, _)| name.to_lowercase());
    content
}

fn link(kind: &str, summary: &InstanceContentSummary) -> Option<String> {
    match &summary.content_source {
        ContentSource::ModrinthProject { project_id } => Some(format!("https://modrinth.com/{kind}/{project_id}")),
        ContentSource::CurseforgeProject { project_id } => {
            Some(format!("https://www.curseforge.com/projects/{project_id}"))
        },
        ContentSource::Manual | ContentSource::ModrinthUnknown => None,
    }
}

/// No list of mods is bigger than this.
const MAX_FILE: u64 = 1024 * 1024;

enum Step {
    Paste {
        error: Option<SharedString>,
    },
    Looking,
    Found {
        list: FoundList,
        chosen: Vec<bool>,
    },
}

struct AddFromList {
    id: InstanceID,
    loader: Loader,
    minecraft_version: Ustr,
    backend_handle: BackendHandle,
    input: Entity<TextareaState>,
    step: Step,
}

pub fn open(
    id: InstanceID,
    loader: Loader,
    minecraft_version: Ustr,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(6, 12).placeholder(t::mod_list::placeholder()));
    let view = cx.new(|_| AddFromList {
        id,
        loader,
        minecraft_version,
        backend_handle,
        input: input.clone(),
        step: Step::Paste { error: None },
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.pixel_title(t::mod_list::title(), cx).line_height(rems(1.25)).child(view.clone())
    });
    // Opening the dialog moves the focus to it, so this comes after.
    input.update(cx, |input, cx| input.focus(window, cx));
}

impl AddFromList {
    fn look_up(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let (channel, answer) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::FindListedContent {
            id: self.id,
            text,
            channel,
        });
        self.step = Step::Looking;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let answer = answer.await;
            _ = view.update(cx, |view, cx| {
                view.step = match answer {
                    Ok(Ok(list)) if list.content.is_empty() => Step::Paste {
                        error: Some(t::mod_list::nothing_found().into()),
                    },
                    Ok(Ok(list)) => Step::Found {
                        chosen: vec![true; list.content.len()],
                        list,
                    },
                    Ok(Err(error)) => Step::Paste {
                        error: Some(error.into()),
                    },
                    Err(_) => Step::Paste { error: None },
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts what's in a file, such as a CSV file, in the text field.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let text = std::fs::metadata(&path)
                .ok()
                .filter(|metadata| metadata.len() <= MAX_FILE)
                .and_then(|_| std::fs::read_to_string(&path).ok());
            _ = view.update_in(cx, |view, window, cx| {
                match text {
                    Some(text) => {
                        view.input.update(cx, |input, cx| input.set_value(text, window, cx));
                        view.step = Step::Paste { error: None };
                    },
                    None => {
                        view.step = Step::Paste {
                            error: Some(t::mod_list::not_text().into()),
                        }
                    },
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn files(&self) -> Vec<ContentInstallFile> {
        let Step::Found { list, chosen } = &self.step else {
            return Vec::new();
        };
        list.content
            .iter()
            .zip(chosen)
            .filter_map(|(content, chosen)| {
                let ListedState::Available(download) = &content.state else {
                    return None;
                };
                chosen.then(|| ContentInstallFile {
                    replace_old: None,
                    path: ContentInstallPath::automatic(),
                    download: download.clone(),
                    content_source: match download {
                        ContentDownload::Modrinth { project_id, .. } => ContentSource::ModrinthProject {
                            project_id: project_id.clone(),
                        },
                        ContentDownload::Curseforge { project_id, .. } => ContentSource::CurseforgeProject {
                            project_id: *project_id,
                        },
                        ContentDownload::Url { .. } | ContentDownload::File { .. } => ContentSource::Manual,
                    },
                    reason: ContentInstallReason::Standalone,
                })
            })
            .collect()
    }
}

impl Render for AddFromList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let buttons = h_flex().w_full().gap_2().justify_end();
        let content = v_flex().w_full().gap_4();
        match &self.step {
            Step::Paste { error } => content
                .child(t::mod_list::intro())
                .child(Textarea::new(&self.input).pixel_field(cx))
                .children(error.clone().map(|error| div().text_color(cx.theme().danger).child(error)))
                .child(
                    buttons
                        .child(
                            PxButton::new("open-list")
                                .label(t::mod_list::open_file())
                                .on_click(cx.listener(|view, _, window, cx| view.open_file(window, cx))),
                        )
                        .child(
                            PxButton::new("look-up-list")
                                .primary()
                                .label(t::mod_list::look_up())
                                .on_click(cx.listener(|view, _, _, cx| view.look_up(cx))),
                        ),
                ),
            Step::Looking => content.child(h_flex().gap_2().child(Spinner::new()).child(t::mod_list::looking())),
            Step::Found { list, chosen } => {
                let rows = list.content.iter().enumerate().map(|(index, content)| {
                    let row = h_flex()
                        .w_full()
                        .gap_3()
                        .justify_between()
                        .child(div().min_w_0().truncate().child(SharedString::from(content.name.clone())));
                    let note = |text: &'static str| div().flex_none().text_color(muted).child(text);
                    match content.state {
                        ListedState::Available(_) => {
                            row.child(PxToggle::new(("add-listed", index)).checked(chosen[index]).on_click(
                                cx.listener(move |view, checked: &bool, _, cx| {
                                    if let Step::Found { chosen, .. } = &mut view.step {
                                        chosen[index] = *checked;
                                        cx.notify();
                                    }
                                }),
                            ))
                        },
                        ListedState::Installed => row.child(note(t::mod_list::installed())),
                        ListedState::Blocked => row.child(note(t::mod_list::blocked())),
                        ListedState::NoVersion => row.child(note(t::mod_list::no_version())),
                    }
                });
                let count = self.files().len();
                content
                    .child(v_flex().id("listed-content").max_h_80().overflow_y_scroll().gap_2().pr_2().children(rows))
                    .when(!list.unknown.is_empty(), |this| {
                        this.child(
                            v_flex().text_color(muted).child(t::mod_list::unknown(list.unknown.len())).child(
                                v_flex()
                                    .id("unknown-lines")
                                    .max_h_32()
                                    .overflow_y_scroll()
                                    .children(list.unknown.iter().map(|line| div().truncate().child(line.clone()))),
                            ),
                        )
                    })
                    .child(
                        buttons
                            .child(PxButton::new("back-to-list").ghost().label(t::mod_list::back()).on_click(
                                cx.listener(|view, _, _, cx| {
                                    view.step = Step::Paste { error: None };
                                    cx.notify();
                                }),
                            ))
                            .child(
                                PxButton::new("add-listed")
                                    .primary()
                                    .disabled(count == 0)
                                    .label(t::mod_list::add(count))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        let content = ContentInstall {
                                            target: InstallTarget::Instance(view.id),
                                            loader: view.loader,
                                            minecraft_version: view.minecraft_version,
                                            files: view.files().into(),
                                        };
                                        window.close_dialog(cx);
                                        crate::root::start_install(content, &view.backend_handle, window, cx);
                                    })),
                            ),
                    )
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::csv_field;

    #[test]
    fn csv_fields() {
        for (text, field) in [
            ("Sodium", "Sodium"),
            ("Mod, the \"best\"", "\"Mod, the \"\"best\"\"\""),
            ("a\r\nb", "a  b"),
            ("", ""),
        ] {
            assert_eq!(csv_field(text), field);
        }
    }
}
