//! Minecraft Bedrock Edition: starting it, and its add-ons.

use std::{path::Path, sync::Arc, time::Duration};

use bridge::{bedrock::{Bedrock, BedrockGame, BedrockMac, BedrockMacStep, BedrockPack, BedrockPackKind, BedrockTask}, message::MessageToBackend, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme as _, Icon, WindowExt, h_flex, notification::{Notification, NotificationType}, v_flex};

use crate::{
    component::{pixel::{Frame, FrameColors, display_font, is_pixel, token_color, token_px}, pixel_button::PxButton},
    entity::DataEntities,
    icon::PandoraIcon,
    modals::world::format_size,
    pages::page::Page,
    png_render_cache,
    ui::PageType,
};

/// Starts Minecraft for Windows.
const PLAY: &str = "minecraft://";
const GET_WINDOWS: &str = "https://apps.microsoft.com/detail/9NBLGGH2JHXJ";
const ROSETTA_LICENSE: &str = "https://www.apple.com/legal/sla/";
/// How often to look again while something runs that this page didn't start.
const LOOK_AGAIN: Duration = Duration::from_secs(10);

pub struct BedrockPage {
    data: DataEntities,
    /// `None` while looking for it.
    bedrock: Option<Bedrock>,
    busy: bool,
    /// A newer version for a Mac. On Windows the Microsoft Store has them.
    update: Option<Arc<str>>,
    _look_again: Task<()>,
}

impl BedrockPage {
    pub fn new(data: &DataEntities, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self { data: data.clone(), bedrock: None, busy: false, update: None, _look_again: Task::ready(()) };
        page.load(cx);
        page.find_update(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (channel, bedrock) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::LoadBedrock { channel });
        cx.spawn(async move |page, cx| {
            let Ok(bedrock) = bedrock.await else { return };
            _ = page.update(cx, |page, cx| {
                if let BedrockGame::Mac(mac) = &bedrock.game && !page.busy && (mac.busy || mac.running) {
                    page._look_again = cx.spawn(async move |page, cx| {
                        cx.background_executor().timer(LOOK_AGAIN).await;
                        _ = page.update(cx, |page, cx| page.load(cx));
                    });
                }
                page.bedrock = Some(bedrock);
                cx.notify();
            });
        }).detach();
    }

    fn find_update(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let (channel, update) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::FindBedrockUpdate { channel });
        cx.spawn(async move |page, cx| {
            let Ok(update) = update.await else { return };
            _ = page.update(cx, |page, cx| {
                page.update = update.map(Into::into);
                cx.notify();
            });
        }).detach();
    }

    fn run(&mut self, task: BedrockTask, window: &mut Window, cx: &mut Context<Self>) {
        let modal_action = ModalAction::default();
        let (channel, finished) = tokio::sync::oneshot::channel();
        let (is_play, is_stop) = (task == BedrockTask::Play, task == BedrockTask::Stop);
        self.data.backend_handle.send(MessageToBackend::RunBedrockTask { task, modal_action: modal_action.clone(), channel });
        if !is_stop {
            self.busy = true;
        }
        if is_play && let Some(Bedrock { game: BedrockGame::Mac(mac), .. }) = &mut self.bedrock {
            mac.running = true;
        } else if !is_stop {
            // Only shows the progress. The answer below says how it went.
            crate::modals::generic::show_notification(window, cx, t::bedrock::failed().into(), modal_action);
        }
        cx.notify();

        // The game can close long after leaving this page.
        let page = cx.entity().downgrade();
        window.spawn(cx, async move |cx| {
            let Ok(result) = finished.await else { return };
            _ = cx.update(|window, cx| {
                if let Err(err) = result {
                    let title = if is_play { t::bedrock::play_failed() } else { t::bedrock::failed() };
                    window.push_notification(Notification::new().with_type(NotificationType::Error).title(title).message(SharedString::from(err)).autohide(false), cx);
                }
                _ = page.update(cx, |page, cx| {
                    if !is_stop {
                        page.busy = false;
                    }
                    page.load(cx);
                    page.find_update(cx);
                });
            });
        }).detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(files))) = picked.await else { return };
            let name = files.first().and_then(|file| file.file_name()).unwrap_or_default().to_string_lossy().into_owned();
            let Ok(added) = page.update(cx, |page, cx| {
                page.busy = true;
                cx.notify();
                let (channel, added) = tokio::sync::oneshot::channel();
                page.data.backend_handle.send(MessageToBackend::AddBedrockPacks { files, channel });
                added
            }) else { return };
            let Ok(added) = added.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match added.and_then(|added| crate::modals::bedrock_install::open_files(added, &name)) {
                    Ok(text) => window.push_notification((NotificationType::Success, SharedString::from(text)), cx),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.busy = false;
                page.load(cx);
            });
        }).detach();
    }

    fn delete(&mut self, pack: &BedrockPack, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let (channel, deleted) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::DeleteBedrockPack { path: pack.path.clone(), channel });
        let name = pack.name.clone();
        cx.spawn_in(window, async move |page, cx| {
            let Ok(deleted) = deleted.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match deleted {
                    Ok(()) => window.push_notification((NotificationType::Info, SharedString::from(t::bedrock::deleted(&name))), cx),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.busy = false;
                page.load(cx);
            });
        }).detach();
    }

    fn find_button(&self) -> PxButton {
        PxButton::new("find-packs").icon(PandoraIcon::Search).label(t::bedrock::find())
            .on_click(|_, window, cx| crate::root::switch_page(PageType::BedrockBrowse, &[PageType::Library, PageType::Bedrock], window, cx))
    }

    fn add_button(&self, cx: &mut Context<Self>) -> PxButton {
        PxButton::new("add-pack").icon(PandoraIcon::Plus).label(t::bedrock::add()).disabled(self.busy)
            .on_click(cx.listener(|page, _, window, cx| page.add(window, cx)))
    }

    fn folder_button(&self, folder: &Path) -> PxButton {
        let folder = folder.to_path_buf();
        PxButton::new("bedrock-folder").ghost().icon(PandoraIcon::FolderOpen).label(t::bedrock::open_folder())
            .on_click(move |_, window, cx| crate::open_folder(&folder, window, cx))
    }

    /// Everything on a Mac, except for the title.
    fn render_mac(&self, mac: &BedrockMac, packs: AnyElement, cx: &mut Context<Self>) -> Div {
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let about = |text: SharedString| div().text_color(muted).child(text);
        let busy = self.busy || mac.busy;
        let task = |id: &'static str, icon: PandoraIcon, label: SharedString, task: BedrockTask, cx: &mut Context<Self>| {
            PxButton::new(id).icon(icon).label(label).disabled(busy)
                .on_click(cx.listener(move |page, _, window, cx| page.run(task.clone(), window, cx)))
        };
        let content = v_flex().gap(token_px("space-4", 16.0, cx));

        match &mac.step {
            BedrockMacStep::SetUp => content.child(about(t::bedrock::mac_set_up().into())).child(about(t::bedrock::mac_set_up_size().into()))
                .child(h_flex().child(task("bedrock-set-up", PandoraIcon::Download, t::bedrock::set_up().into(), BedrockTask::SetUp, cx).primary())),
            BedrockMacStep::Rosetta => content.child(about(t::bedrock::mac_rosetta().into())).child(h_flex().gap_2()
                .child(task("bedrock-rosetta", PandoraIcon::Download, t::bedrock::rosetta_install().into(), BedrockTask::InstallRosetta, cx).primary())
                .child(PxButton::new("rosetta-license").ghost().icon(PandoraIcon::ExternalLink).label(t::bedrock::rosetta_license())
                    .on_click(|_, _, cx| cx.open_url(ROSETTA_LICENSE)))),
            BedrockMacStep::SignIn => content.child(about(t::bedrock::mac_sign_in().into()))
                .child(h_flex().child(task("bedrock-sign-in", PandoraIcon::User, t::bedrock::sign_in().into(), BedrockTask::SignIn, cx).primary())),
            BedrockMacStep::Download => content.child(about(t::bedrock::mac_download().into()))
                .child(h_flex().child(task("bedrock-download", PandoraIcon::Download, t::bedrock::download().into(), BedrockTask::Download { version: None }, cx).primary())),
            BedrockMacStep::Failed(err) => content.child(about(SharedString::new(err.clone())))
                .child(h_flex().child(PxButton::new("bedrock-again").primary().icon(PandoraIcon::RefreshCcw).label(t::bedrock::try_again()).on_click(cx.listener(|page, _, _, cx| {
                    page.bedrock = None;
                    page.load(cx);
                    cx.notify();
                })))),
            BedrockMacStep::Ready => {
                let version = mac.version.as_deref().unwrap_or_default();
                let version = match &mac.account {
                    Some(account) => t::bedrock::version_and_account(version, account),
                    None => t::bedrock::version(version),
                };
                let play = if mac.running {
                    PxButton::new("stop-bedrock").danger().icon(PandoraIcon::Close).label(t::shell::stop())
                        .on_click(cx.listener(|page, _, window, cx| page.run(BedrockTask::Stop, window, cx)))
                } else {
                    task("play-bedrock", PandoraIcon::Play, t::shell::play().into(), BedrockTask::Play, cx).primary()
                };
                let old_versions = mac.old_versions.iter().enumerate().map(|(index, (version, folder))| {
                    let task = BedrockTask::DeleteVersion { folder: folder.clone() };
                    h_flex().gap_2().child(about(t::bedrock::old_version(version).to_string().into()))
                        .child(PxButton::new(("delete-version", index)).ghost().icon(PandoraIcon::Trash2).label(t::bedrock::delete_version()).disabled(busy || mac.running)
                            .on_click(cx.listener(move |page, _, window, cx| page.run(task.clone(), window, cx))))
                }).collect::<Vec<_>>();
                content.child(div().child(SharedString::from(version.to_string()))).child(about(t::bedrock::mac_ready().into()))
                    .child(h_flex().flex_wrap().gap_2().child(play)
                        .when_some(self.update.clone().filter(|_| !mac.running), |this, version| {
                            let label = t::bedrock::update(&version).to_string().into();
                            this.child(task("bedrock-update", PandoraIcon::Download, label, BedrockTask::Download { version: Some(version) }, cx))
                        })
                        .child(self.find_button())
                        .child(self.add_button(cx))
                        .when_some(mac.packs.as_deref().filter(|folder| folder.is_dir()), |this, folder| this.child(self.folder_button(folder)))
                        .when_some(mac.app.clone(), |this, app| this.child(PxButton::new("open-blockintosh").ghost().icon(PandoraIcon::Settings).label(t::bedrock::open_blockintosh())
                            .on_click(move |_, window, cx| show_error(open::that_detached(&app), window, cx)))))
                    .children(old_versions)
                    .child(packs)
            },
        }
    }

    fn render_pack(&self, index: usize, pack: &BedrockPack, is_last: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let art_bg = token_color("bg-active", cx).unwrap_or(theme.muted);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let art = match pack.icon.clone() {
            Some(icon) => png_render_cache::render_with_transform(icon, png_render_cache::ImageTransformation::Resize { width: 32, height: 32 }, cx).size(px(32.0)).into_any_element(),
            None => Icon::new(PandoraIcon::Box).size(if is_pixel(cx) { px(24.0) } else { px(16.0) }).into_any_element(),
        };
        let kind = match pack.kind {
            BedrockPackKind::Behavior => t::bedrock::behavior(),
            BedrockPackKind::Resources => t::bedrock::resources(),
            BedrockPackKind::Skins => t::bedrock::skins(),
        };
        let deleted = pack.clone();
        h_flex().w_full().gap(token_px("space-3", 12.0, cx)).px(px(14.0)).py(px(10.0))
            .when(!is_last, |this| this.border_b(border_width).border_color(border))
            .child(div().size(px(32.0)).flex_none().flex().items_center().justify_center().bg(art_bg).text_color(muted).child(art))
            .child(v_flex().flex_1().min_w_0()
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(pack.name.clone())))
                .child(div().truncate().text_sm().text_color(muted).child(format!("{kind} · {} · {}", pack.version, format_size(pack.size)))))
            .child(PxButton::new(("delete-pack", index)).ghost().icon(PandoraIcon::Trash2).disabled(self.busy)
                .on_click(cx.listener(move |page, _, window, cx| page.delete(&deleted, window, cx))))
    }
}

fn show_error(result: std::io::Result<()>, window: &mut Window, cx: &mut App) {
    if let Err(err) = result {
        window.push_notification((NotificationType::Error, SharedString::from(t::bedrock::error(&err.to_string()))), cx);
    }
}

impl Page for BedrockPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        true
    }
}

impl Render for BedrockPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let colors = FrameColors {
            fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
            border: Some(token_color("border", cx).unwrap_or(theme.border)),
            bevel_top: token_color("bevel-light", cx),
            bevel_bottom: None,
        };
        let content = v_flex().p(token_px("space-6", 32.0, cx)).gap(token_px("space-4", 16.0, cx)).max_w(px(720.0))
            .child(div().font_family(display_font(cx)).text_size(px(26.0)).line_height(px(30.0)).font_weight(FontWeight::SEMIBOLD).child(t::bedrock::title()));
        let about = |text: &'static str| div().text_color(muted).child(text);
        let Some(bedrock) = &self.bedrock else { return content.child(about(t::bedrock::loading())) };
        let packs = &bedrock.packs;
        let rows = packs.iter().enumerate().fold(v_flex(), |rows, (index, pack)| rows.child(self.render_pack(index, pack, index + 1 == packs.len(), cx)));
        let packs = if packs.is_empty() { about(t::bedrock::none()).into_any_element() } else { Frame::new(colors).large().render("bedrock-packs", rows, cx).into_any_element() };

        match &bedrock.game {
            BedrockGame::Unavailable => content.child(about(t::bedrock::unavailable())),
            BedrockGame::Missing => content.child(about(t::bedrock::windows_missing()))
                .child(h_flex().child(PxButton::new("get-bedrock").primary().icon(PandoraIcon::ExternalLink).label(t::bedrock::get_windows())
                    .on_click(|_, _, cx| cx.open_url(GET_WINDOWS)))),
            BedrockGame::Mac(mac) => content.child(self.render_mac(mac, packs, cx)),
            BedrockGame::Windows { folder } => content.child(about(t::bedrock::windows()))
                .child(h_flex().gap_2()
                    .child(PxButton::new("play-bedrock").primary().icon(PandoraIcon::Play).label(t::shell::play())
                        .on_click(|_, window, cx| show_error(open::that_detached(PLAY), window, cx)))
                    .child(self.find_button())
                    .child(self.add_button(cx))
                    .child(self.folder_button(folder)))
                .child(packs),
        }
    }
}
