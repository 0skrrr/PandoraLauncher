//! The content of an instance as text, and adding what is in such a list.

use bridge::{
    handle::BackendHandle,
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{InstanceContentSummary, InstanceID},
    message::MessageToBackend,
    mod_list::{FoundList, ListedState},
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, input::{Textarea, TextareaState}, spinner::Spinner, v_flex};
use schema::{content::{ContentInstallReason, ContentSource}, loader::Loader};
use ustr::Ustr;

use crate::component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField, pixel_toggle::PxToggle};

/// One line for each file, with a link if it's on Modrinth or CurseForge. `kind` is what Modrinth
/// calls it in links.
pub fn to_text(title: &str, kind: &str, content: &[InstanceContentSummary]) -> String {
    let mut text = format!("# {title}\n");
    let mut content: Vec<_> = content.iter().map(|summary| (summary.content_summary.name.as_ref().unwrap_or(&summary.filename), summary)).collect();
    content.sort_by_key(|(name, _)| name.to_lowercase());
    for (name, summary) in content {
        text += &format!("- {name} {} ", summary.content_summary.version_str);
        text += &match &summary.content_source {
            ContentSource::ModrinthProject { project_id } => format!("https://modrinth.com/{kind}/{project_id}"),
            ContentSource::CurseforgeProject { project_id } => format!("https://www.curseforge.com/projects/{project_id}"),
            ContentSource::Manual | ContentSource::ModrinthUnknown => format!("({})", summary.filename.trim_end_matches(".disabled")),
        };
        text += if summary.enabled { "\n" } else { " (off)\n" };
    }
    text
}

enum Step {
    Paste { error: Option<SharedString> },
    Looking,
    Found { list: FoundList, chosen: Vec<bool> },
}

struct AddFromList {
    id: InstanceID,
    loader: Loader,
    minecraft_version: Ustr,
    backend_handle: BackendHandle,
    input: Entity<TextareaState>,
    step: Step,
}

pub fn open(id: InstanceID, loader: Loader, minecraft_version: Ustr, backend_handle: BackendHandle, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(6, 12).placeholder(t::mod_list::placeholder()));
    let view = cx.new(|_| AddFromList { id, loader, minecraft_version, backend_handle, input: input.clone(), step: Step::Paste { error: None } });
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
        self.backend_handle.send(MessageToBackend::FindListedContent { id: self.id, text, channel });
        self.step = Step::Looking;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let answer = answer.await;
            _ = view.update(cx, |view, cx| {
                view.step = match answer {
                    Ok(Ok(list)) if list.content.is_empty() => Step::Paste { error: Some(t::mod_list::nothing_found().into()) },
                    Ok(Ok(list)) => Step::Found { chosen: vec![true; list.content.len()], list },
                    Ok(Err(error)) => Step::Paste { error: Some(error.into()) },
                    Err(_) => Step::Paste { error: None },
                };
                cx.notify();
            });
        }).detach();
    }

    fn files(&self) -> Vec<ContentInstallFile> {
        let Step::Found { list, chosen } = &self.step else {
            return Vec::new();
        };
        list.content.iter().zip(chosen).filter_map(|(content, chosen)| {
            let ListedState::Available(download) = &content.state else { return None };
            chosen.then(|| ContentInstallFile {
                replace_old: None,
                path: ContentInstallPath::automatic(),
                download: download.clone(),
                content_source: match download {
                    ContentDownload::Modrinth { project_id, .. } => ContentSource::ModrinthProject { project_id: project_id.clone() },
                    ContentDownload::Curseforge { project_id, .. } => ContentSource::CurseforgeProject { project_id: *project_id },
                    ContentDownload::Url { .. } | ContentDownload::File { .. } => ContentSource::Manual,
                },
                reason: ContentInstallReason::Standalone,
            })
        }).collect()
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
                .child(buttons.child(PxButton::new("look-up-list").primary().label(t::mod_list::look_up()).on_click(cx.listener(|view, _, _, cx| view.look_up(cx))))),
            Step::Looking => content
                .child(h_flex().gap_2().child(Spinner::new()).child(t::mod_list::looking())),
            Step::Found { list, chosen } => {
                let rows = list.content.iter().enumerate().map(|(index, content)| {
                    let row = h_flex().w_full().gap_3().justify_between().child(div().min_w_0().truncate().child(SharedString::from(content.name.clone())));
                    let note = |text: &'static str| div().flex_none().text_color(muted).child(text);
                    match content.state {
                        ListedState::Available(_) => row.child(PxToggle::new(("add-listed", index)).checked(chosen[index]).on_click(cx.listener(move |view, checked: &bool, _, cx| {
                            if let Step::Found { chosen, .. } = &mut view.step {
                                chosen[index] = *checked;
                                cx.notify();
                            }
                        }))),
                        ListedState::Installed => row.child(note(t::mod_list::installed())),
                        ListedState::Blocked => row.child(note(t::mod_list::blocked())),
                        ListedState::NoVersion => row.child(note(t::mod_list::no_version())),
                    }
                });
                let count = self.files().len();
                content
                    .child(v_flex().id("listed-content").max_h_80().overflow_y_scroll().gap_2().pr_2().children(rows))
                    .when(!list.unknown.is_empty(), |this| this.child(v_flex().text_color(muted)
                        .child(t::mod_list::unknown(list.unknown.len()))
                        .child(v_flex().id("unknown-lines").max_h_32().overflow_y_scroll()
                            .children(list.unknown.iter().map(|line| div().truncate().child(line.clone()))))))
                    .child(buttons
                        .child(PxButton::new("back-to-list").ghost().label(t::mod_list::back()).on_click(cx.listener(|view, _, _, cx| {
                            view.step = Step::Paste { error: None };
                            cx.notify();
                        })))
                        .child(PxButton::new("add-listed").primary().disabled(count == 0).label(t::mod_list::add(count)).on_click(cx.listener(|view, _, window, cx| {
                            let content = ContentInstall {
                                target: InstallTarget::Instance(view.id),
                                loader: view.loader,
                                minecraft_version: view.minecraft_version,
                                files: view.files().into(),
                            };
                            window.close_dialog(cx);
                            crate::root::start_install(content, &view.backend_handle, window, cx);
                        }))))
            },
        }
    }
}
