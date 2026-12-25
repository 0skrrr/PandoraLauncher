//! Links files that were added by hand to what they are on Modrinth or CurseForge, so that they
//! get updates. For one file the user picks from everything with a similar name; for many, each
//! has its best match and a switch.

use std::sync::Arc;

use bridge::{
    instance::{InstanceContentID, InstanceContentSummary, InstanceID},
    message::MessageToBackend,
    online_match::{Certainty, ContentLink, FoundMatches, LocalFile, OnlineMatch},
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt, h_flex,
    input::{Input, InputState},
    skeleton::Skeleton,
    spinner::Spinner,
    v_flex,
};
use schema::{content::ContentSource, loader::Loader};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField, pixel_toggle::PxToggle},
    entity::DataEntities,
    icon::PandoraIcon,
};

/// Whether this was added by hand and can be linked. Folders can't, because sites only have files.
pub fn can_link(summary: &InstanceContentSummary) -> bool {
    summary.content_source == ContentSource::Manual && summary.content_summary.hash != [0; 20]
}

struct LinkMods {
    id: InstanceID,
    data: DataEntities,
    content_ids: Vec<InstanceContentID>,
    /// What to search for. Only for a single file.
    query: Option<Entity<InputState>>,
    /// `None` while searching.
    found: Option<FoundMatches>,
    /// For each of the found files, whether to link it to its best match.
    chosen: Vec<bool>,
    _search: Task<()>,
}

/// Lets the user pick what one file is.
pub fn open_one(
    id: InstanceID,
    summary: &InstanceContentSummary,
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    let name = summary.content_summary.name.clone().unwrap_or_else(|| summary.filename.clone());
    let query = cx.new(|cx| InputState::new(window, cx).placeholder(t::link_mod::search_placeholder()));
    let view = LinkMods::new(id, vec![summary.id], Some(query.clone()), data, cx);
    window.open_dialog(cx, move |dialog, _, cx| {
        let search = view.clone();
        dialog
            .pixel_title(SharedString::from(t::link_mod::title(&name)), cx)
            .submit_on_enter(&query, move |_, cx| search.update(cx, |view, cx| view.search(cx)))
            .width(px(560.0))
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

/// Looks up all of `content` that was added by hand at once.
pub fn open_all(
    id: InstanceID,
    content: &[InstanceContentSummary],
    data: &DataEntities,
    window: &mut Window,
    cx: &mut App,
) {
    let content_ids = content.iter().filter(|summary| can_link(summary)).map(|summary| summary.id).collect();
    let view = LinkMods::new(id, content_ids, None, data, cx);
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::link_mod::title_all(), cx)
            .width(px(560.0))
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

/// Undoes a link.
pub fn unlink(hash: [u8; 20], data: &DataEntities) {
    data.backend_handle.send(MessageToBackend::LinkContent {
        links: vec![ContentLink { hash, to: None }],
    });
}

fn site(source: &ContentSource) -> &'static str {
    match source {
        ContentSource::CurseforgeProject { .. } => t::curseforge::name(),
        _ => t::modrinth::name(),
    }
}

/// Who made it and where it is.
fn origin(online: &OnlineMatch) -> SharedString {
    let site = site(&online.source);
    if online.author.is_empty() {
        site.into()
    } else {
        format!("{} · {site}", t::instance::content::by(&online.author)).into()
    }
}

impl LinkMods {
    fn new(
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
        query: Option<Entity<InputState>>,
        data: &DataEntities,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let mut view = Self {
                id,
                data: data.clone(),
                content_ids,
                query,
                found: None,
                chosen: Vec::new(),
                _search: Task::ready(()),
            };
            view.search(cx);
            view
        })
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self
            .query
            .as_ref()
            .map(|query| query.read(cx).value().trim().to_string())
            .filter(|query| !query.is_empty());
        let (channel, answer) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::FindOnlineMatches {
            id: self.id,
            content_ids: self.content_ids.clone(),
            query: query.map(Arc::from),
            channel,
        });
        self.found = None;
        cx.notify();
        // A new search drops the one before.
        self._search = cx.spawn(async move |view, cx| {
            let found = answer.await.unwrap_or_default();
            _ = view.update(cx, |view, cx| {
                view.chosen = found
                    .files
                    .iter()
                    .map(|file| file.matches.first().is_some_and(|best| best.certainty >= Certainty::SameName))
                    .collect();
                view.found = Some(found);
                cx.notify();
            });
        });
    }

    fn link(&self, links: Vec<ContentLink>, window: &mut Window, cx: &mut App) {
        self.data.backend_handle.send(MessageToBackend::LinkContent { links });
        window.close_dialog(cx);
        // Shows right away what can be updated. Without a mod loader Pandora can't check that.
        let entry = self.data.instances.read(cx).entries.get(&self.id).cloned();
        if entry.is_some_and(|entry| entry.read(cx).configuration.loader != Loader::Vanilla) {
            crate::root::start_update_check(self.id, &self.data.backend_handle, window, cx);
        }
    }

    fn render_match(
        &self,
        index: usize,
        hash: [u8; 20],
        online: &OnlineMatch,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let icon = match &online.icon_url {
            Some(url) => gpui::img(SharedUri::from(url)).with_fallback(|| Skeleton::new().size_10().into_any_element()),
            None => gpui::img(ImageSource::Resource(Resource::Embedded("images/default_mod.png".into()))),
        };
        let note = match online.certainty {
            Certainty::SameFile => Some(t::link_mod::same_file()),
            Certainty::SameName => Some(t::link_mod::same_name()),
            Certainty::SimilarName | Certainty::Different => None,
        };
        let url = online.url.clone();
        let online = online.clone();
        h_flex()
            .w_full()
            .gap_3()
            .child(icon.size_10().flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().min_w_0().truncate().child(SharedString::new(online.name.clone())))
                            .children(
                                note.map(|note| div().flex_none().text_sm().text_color(cx.theme().success).child(note)),
                            ),
                    )
                    .child(div().text_sm().text_color(muted).truncate().child(origin(&online)))
                    .when(!online.description.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .truncate()
                                .child(SharedString::new(online.description.clone())),
                        )
                    }),
            )
            .child(
                PxButton::new(("open-match", index))
                    .ghost()
                    .icon(PandoraIcon::ExternalLink)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .child(PxButton::new(("link-match", index)).label(t::link_mod::link()).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.link(
                        vec![ContentLink {
                            hash,
                            to: Some(online.clone()),
                        }],
                        window,
                        cx,
                    );
                },
            )))
    }

    fn render_one(&self, found: &FoundMatches, cx: &mut Context<Self>) -> Div {
        let (hash, matches) = found.files.first().map_or(([0; 20], &[][..]), |file| (file.hash, &*file.matches));
        if matches.is_empty() && found.failed.len() < 2 {
            return div().text_color(cx.theme().muted_foreground).child(t::link_mod::nothing_similar());
        }
        let rows: Vec<_> = matches
            .iter()
            .enumerate()
            .map(|(index, online)| self.render_match(index, hash, online, cx).into_any_element())
            .collect();
        div().child(v_flex().id("online-matches").max_h_96().overflow_y_scroll().gap_3().pr_2().children(rows))
    }

    fn render_all(&self, found: &FoundMatches, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = found
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| {
                let best = file.matches.first()?;
                let certainty = match best.certainty {
                    Certainty::SameFile => t::link_mod::same_file(),
                    Certainty::SameName => t::link_mod::same_name(),
                    Certainty::SimilarName | Certainty::Different => t::link_mod::similar_name(),
                };
                Some(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .justify_between()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(SharedString::new(file.name.clone())))
                                .child(div().text_sm().text_color(muted).truncate().child(format!(
                                    "{certainty}: {} · {}",
                                    best.name,
                                    origin(best)
                                ))),
                        )
                        .child(PxToggle::new(("link-file", index)).checked(self.chosen[index]).on_click(cx.listener(
                            move |view, checked: &bool, _, cx| {
                                view.chosen[index] = *checked;
                                cx.notify();
                            },
                        ))),
                )
            })
            .collect();
        let not_found: Vec<&LocalFile> = found.files.iter().filter(|file| file.matches.is_empty()).collect();
        let links: Vec<ContentLink> = found
            .files
            .iter()
            .zip(&self.chosen)
            .filter(|(_, chosen)| **chosen)
            .filter_map(|(file, _)| {
                Some(ContentLink {
                    hash: file.hash,
                    to: Some(file.matches.first()?.clone()),
                })
            })
            .collect();

        v_flex()
            .w_full()
            .gap_4()
            .when(!rows.is_empty(), |this| {
                this.child(t::link_mod::intro_all())
                    .child(v_flex().id("files-to-link").max_h_80().overflow_y_scroll().gap_2().pr_2().children(rows))
            })
            .when(!not_found.is_empty(), |this| {
                this.child(v_flex().text_color(muted).child(t::link_mod::not_found(not_found.len())).child(
                    v_flex().id("files-not-found").max_h_32().overflow_y_scroll().children(
                        not_found.iter().map(|file| div().truncate().child(SharedString::new(file.name.clone()))),
                    ),
                ))
            })
            .child(
                h_flex().w_full().justify_end().child(
                    PxButton::new("link-files")
                        .primary()
                        .disabled(links.is_empty())
                        .label(t::link_mod::link_count(links.len()))
                        .on_click(cx.listener(move |view, _, window, cx| view.link(links.clone(), window, cx))),
                ),
            )
    }
}

impl Render for LinkMods {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = self.query.as_ref().map(|query| {
            h_flex()
                .w_full()
                .gap_2()
                .child(div().flex_1().child(Input::new(query).pixel_field(cx)))
                .child(
                    PxButton::new("search-match")
                        .label(t::link_mod::search())
                        .on_click(cx.listener(|view, _, _, cx| view.search(cx))),
                )
        });
        let content = v_flex()
            .w_full()
            .gap_4()
            .when(search.is_some(), |this| this.child(t::link_mod::intro()))
            .children(search);
        let Some(found) = &self.found else {
            return content.child(h_flex().gap_2().child(Spinner::new()).child(t::link_mod::looking()));
        };
        let failed = found.failed.iter().map(|(site, error)| {
            div()
                .text_color(cx.theme().danger)
                .child(SharedString::from(t::link_mod::failed(site, error)))
        });
        let content = content.children(failed);
        let results = if self.query.is_some() {
            self.render_one(found, cx)
        } else {
            self.render_all(found, cx)
        };
        content.child(results)
    }
}
