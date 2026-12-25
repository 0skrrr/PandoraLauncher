//! Picks which file of a Bedrock add-on or world to install.

use bridge::{bedrock::BedrockInstalled, message::MessageToBackend, meta::MetadataRequest, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, IndexPath, WindowExt,
    dialog::Dialog,
    h_flex,
    notification::NotificationType,
    select::{SearchableVec, Select, SelectItem, SelectState},
    v_flex,
};
use schema::curseforge::{
    CurseforgeBedrockClassId, CurseforgeFile, CurseforgeGetModFilesRequest, CurseforgeGetModFilesResult, CurseforgeHit,
    CurseforgeReleaseType,
};

use crate::{
    component::{pixel::token_color, pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField},
    entity::{
        DataEntities,
        metadata::{AsMetadataResult, FrontendMetadata, FrontendMetadataResult, FrontendMetadataState},
    },
    icon::PandoraIcon,
};

struct InstallBedrock {
    data: DataEntities,
    hit: CurseforgeHit,
    files: Entity<FrontendMetadataState>,
    /// `None` until the files are here.
    select: Option<Entity<SelectState<SearchableVec<FileItem>>>>,
    _retry: Task<()>,
}

pub fn open(hit: CurseforgeHit, data: &DataEntities, window: &mut Window, cx: &mut App) {
    let dialog = cx.new(|cx| {
        let files = request_files(hit.id, data, cx);
        InstallBedrock {
            data: data.clone(),
            hit,
            files,
            select: None,
            _retry: Task::ready(()),
        }
    });
    window.open_dialog(cx, move |modal, window, cx| {
        dialog.update(cx, |dialog, cx| dialog.render(modal, window, cx))
    });
}

fn request_files(mod_id: u32, data: &DataEntities, cx: &mut Context<InstallBedrock>) -> Entity<FrontendMetadataState> {
    let request = CurseforgeGetModFilesRequest {
        mod_id,
        game_version: None,
        mod_loader_type: None,
        release_types: None,
        page_size: None,
    };
    let files = FrontendMetadata::request(&data.metadata, MetadataRequest::CurseforgeGetModFiles(request), cx);
    cx.observe(&files, |_, _, cx| cx.notify()).detach();
    files
}

impl InstallBedrock {
    fn render(&mut self, modal: Dialog, window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let modal = modal.pixel_title(SharedString::from(t::instance::content::install::title(&self.hit.name)), cx);
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);

        if self.select.is_none() {
            let result: FrontendMetadataResult<CurseforgeGetModFilesResult> = self.files.read(cx).result();
            let items: Vec<FileItem> = match result {
                FrontendMetadataResult::Loading => return modal.child(t::instance::content::install::loading_files()),
                FrontendMetadataResult::Error(error, alive) => {
                    if let Some(alive) = alive {
                        self._retry = cx.spawn(async move |dialog, cx| {
                            alive.await_notification().await;
                            _ = dialog.update(cx, |dialog, cx| {
                                dialog.files = request_files(dialog.hit.id, &dialog.data, cx);
                                cx.notify();
                            });
                        });
                    }
                    return modal.child(SharedString::from(t::instance::content::install::error_loading_files(&error)));
                },
                FrontendMetadataResult::Loaded(result) => result.data.iter().cloned().map(FileItem).collect(),
            };
            if items.is_empty() {
                return modal.child(t::bedrock::no_files());
            }
            let is_release = |item: &FileItem| item.0.release_type == CurseforgeReleaseType::Release as u32;
            // Some maps also have a file with only the add-ons for it.
            let is_map = self.hit.class_id == Some(CurseforgeBedrockClassId::Maps as u32);
            let is_world = |item: &FileItem| {
                [".mcworld", ".mctemplate", ".zip"]
                    .iter()
                    .any(|end| item.0.file_name.to_lowercase().ends_with(end))
            };
            let newest = items
                .iter()
                .position(|item| is_release(item) && (!is_map || is_world(item)))
                .or_else(|| items.iter().position(is_release))
                .unwrap_or(0);
            self.select = Some(cx.new(|cx| {
                SelectState::new(SearchableVec::new(items), Some(IndexPath::default().row(newest)), window, cx)
                    .searchable(true)
            }));
        }
        let Some(select) = &self.select else { return modal };
        let content = v_flex().gap_3().child(
            Select::new(select)
                .title_prefix(t::instance::content::filename_prefix())
                .search_placeholder(t::common::search())
                .pixel_field(cx),
        );
        let Some(FileItem(file)) = select.read(cx).selected_value().cloned() else {
            return modal.child(content);
        };

        let versions = file
            .game_versions
            .as_ref()
            .map(|versions| versions.iter().map(|version| version.as_str()).collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let content = content.when(!versions.is_empty(), |this| {
            this.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(SharedString::from(t::bedrock::for_versions(&versions))),
            )
        });

        if file.download_url.is_none() {
            let page = self
                .hit
                .links
                .as_ref()
                .map(|links| format!("{}/download/{}", links.website_url.trim_end_matches('/'), file.id));
            return modal.child(content.child(t::bedrock::blocked()).when_some(page, |this, page| {
                this.child(
                    h_flex().child(
                        PxButton::new("bedrock-open-curseforge")
                            .primary()
                            .icon(PandoraIcon::ExternalLink)
                            .label(t::bedrock::open_curseforge())
                            .on_click(move |_, _, cx| cx.open_url(&page)),
                    ),
                )
            }));
        }

        let (data, name) = (self.data.clone(), SharedString::new(self.hit.name.clone()));
        modal.child(
            content.child(
                h_flex().child(
                    PxButton::new("bedrock-install")
                        .primary()
                        .icon(PandoraIcon::Download)
                        .label(t::instance::content::install::label())
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            install(file.clone(), name.clone(), &data, window, cx);
                        }),
                ),
            ),
        )
    }
}

fn install(file: CurseforgeFile, name: SharedString, data: &DataEntities, window: &mut Window, cx: &mut App) {
    let modal_action = ModalAction::default();
    let (channel, installed) = tokio::sync::oneshot::channel();
    data.backend_handle.send(MessageToBackend::InstallBedrockFile {
        file: Box::new(file),
        modal_action: modal_action.clone(),
        channel,
    });
    // Only shows the progress. The answer below says how it went.
    crate::modals::generic::show_notification(window, cx, t::bedrock::install_error().into(), modal_action);
    window
        .spawn(cx, async move |cx| {
            let Ok(installed) = installed.await else { return };
            _ = cx.update(|window, cx| {
                let (kind, text) = match installed.and_then(|installed| open_files(installed, &name)) {
                    Ok(text) => (NotificationType::Success, text),
                    Err(err) => (NotificationType::Error, format!("{}: {err}", t::bedrock::install_error())),
                };
                window.push_notification((kind, SharedString::from(text)), cx);
            });
        })
        .detach();
}

/// Opens what the game has to add itself. Answers what to tell the user.
pub fn open_files(installed: BedrockInstalled, name: &str) -> Result<String, String> {
    for file in &installed.to_open {
        open::that_detached(file).map_err(|err| t::bedrock::error(&err.to_string()).to_string())?;
    }
    Ok(if !installed.to_open.is_empty() {
        t::bedrock::opened_in_game(name).to_string()
    } else if installed.others > 0 {
        t::bedrock::added_others(name).to_string()
    } else {
        t::bedrock::added(installed.packs).to_string()
    })
}

#[derive(Clone)]
struct FileItem(CurseforgeFile);

impl PartialEq for FileItem {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl SelectItem for FileItem {
    type Value = Self;

    fn title(&self) -> SharedString {
        SharedString::new(self.0.file_name.clone())
    }

    fn value(&self) -> &Self::Value {
        self
    }
}
