//! Minecraft Bedrock Edition: starting it, and its worlds and add-ons.

use std::{path::Path, sync::Arc, time::Duration};

use bridge::{
    bedrock::{
        Bedrock, BedrockGame, BedrockMac, BedrockMacStep, BedrockPack, BedrockPackKind, BedrockSetup, BedrockSyncWith,
        BedrockTask, BedrockVersions, BedrockWorld, BedrockWorldChange,
    },
    message::MessageToBackend,
    modal_action::ModalAction,
};
use chrono::{DateTime, Local};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, WindowExt,
    button::Button,
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    notification::{Notification, NotificationType},
    v_flex,
};

use crate::{
    component::{
        pixel::{Frame, FrameColors, display_font, is_pixel, token_color, token_px},
        pixel_button::{PixelButton, PxButton, PxButtonKind},
    },
    entity::DataEntities,
    icon::PandoraIcon,
    modals::{bedrock as dialogs, world::format_size},
    pages::page::Page,
    png_render_cache,
    ui::PageType,
};

const GET_WINDOWS: &str = "https://apps.microsoft.com/detail/9NBLGGH2JHXJ";
const ROSETTA_LICENSE: &str = "https://www.apple.com/legal/sla/";
/// How often to look again while something runs that this page didn't start.
const LOOK_AGAIN: Duration = Duration::from_secs(10);
/// The same while nothing happens. The game can also be opened without Pandora.
const LOOK_AGAIN_LATER: Duration = Duration::from_secs(30);
/// What Blockintosh allows.
const MAX_SETUP_NAME: usize = 40;

pub struct BedrockPage {
    data: DataEntities,
    /// `None` while looking for it.
    bedrock: Option<Bedrock>,
    busy: bool,
    changing_world: bool,
    /// The versions for a Mac. On Windows the Microsoft Store has them.
    versions: BedrockVersions,
    _look_again: Task<()>,
}

impl BedrockPage {
    pub fn new(data: &DataEntities, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            data: data.clone(),
            bedrock: None,
            busy: false,
            changing_world: false,
            versions: Default::default(),
            _look_again: Task::ready(()),
        };
        page.load(cx);
        page.find_versions(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (channel, bedrock) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::LoadBedrock { channel });
        cx.spawn(async move |page, cx| {
            let Ok(bedrock) = bedrock.await else { return };
            _ = page.update(cx, |page, cx| {
                let is_busy = matches!(&bedrock.game, BedrockGame::Mac(mac) if mac.busy);
                let wait = if is_busy || bedrock.game.is_running() {
                    LOOK_AGAIN
                } else {
                    LOOK_AGAIN_LATER
                };
                page._look_again = cx.spawn(async move |page, cx| {
                    cx.background_executor().timer(wait).await;
                    _ = page.update(cx, |page, cx| page.load(cx));
                });
                page.bedrock = Some(bedrock);
                cx.notify();
            });
        })
        .detach();
    }

    fn find_versions(&mut self, cx: &mut Context<Self>) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let (channel, versions) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::FindBedrockVersions { channel });
        cx.spawn(async move |page, cx| {
            let Ok(versions) = versions.await else { return };
            _ = page.update(cx, |page, cx| {
                page.versions = versions;
                cx.notify();
            });
        })
        .detach();
    }

    /// The versions that can be downloaded and aren't on this Mac.
    pub fn missing_versions(&self) -> Vec<Arc<str>> {
        let Some(Bedrock {
            game: BedrockGame::Mac(mac),
            ..
        }) = &self.bedrock
        else {
            return Vec::new();
        };
        let is_here = |version: &Arc<str>| {
            mac.version.as_ref() == Some(version) || mac.other_versions.iter().any(|(other, _)| other == version)
        };
        self.versions.all.iter().filter(|version| !is_here(version)).cloned().collect()
    }

    pub fn world(&self, path: &str) -> Option<&BedrockWorld> {
        self.bedrock.as_ref()?.worlds.iter().find(|world| &*world.path == path)
    }

    pub fn is_running(&self) -> bool {
        self.bedrock.as_ref().is_some_and(|bedrock| bedrock.game.is_running())
    }

    pub fn is_changing_world(&self) -> bool {
        self.changing_world
    }

    pub fn can_change(&self) -> bool {
        !self.busy && !self.is_running()
    }

    pub fn change_world(
        &mut self,
        path: Arc<str>,
        change: BedrockWorldChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.changing_world = true;
        cx.notify();
        let name = self.world(&path).map(|world| world.name.clone()).unwrap_or_default();
        let done = match &change {
            BedrockWorldChange::Export { .. } => Some(t::bedrock::exported(&name).to_string()),
            BedrockWorldChange::Delete => Some(t::bedrock::deleted(&name).to_string()),
            _ => None,
        };
        let (channel, changed) = tokio::sync::oneshot::channel();
        self.data
            .backend_handle
            .send(MessageToBackend::ChangeBedrockWorld { path, change, channel });
        cx.spawn_in(window, async move |page, cx| {
            let Ok(changed) = changed.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match (changed, done) {
                    (Ok(()), Some(done)) => {
                        window.push_notification((NotificationType::Info, SharedString::from(done)), cx)
                    },
                    (Ok(()), None) => {},
                    (Err(err), _) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.busy = false;
                page.changing_world = false;
                page.load(cx);
            });
        })
        .detach();
    }

    /// Syncs, and first changes what to sync with if `with` is given.
    fn sync(&mut self, with: Option<BedrockSyncWith>, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let (channel, synced) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(match with {
            Some(with) => MessageToBackend::SetBedrockSync { with, channel },
            None => MessageToBackend::SyncBedrock { channel },
        });
        cx.spawn(async move |page, cx| {
            _ = synced.await;
            _ = page.update(cx, |page, cx| {
                page.busy = false;
                page.load(cx);
            });
        })
        .detach();
    }

    fn pick_sync_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |page, cx| {
            let Ok(Ok(Some(mut folders))) = picked.await else {
                return;
            };
            _ = page.update(cx, |page, cx| page.sync(folders.pop().map(BedrockSyncWith::Folder), cx));
        })
        .detach();
    }

    pub fn run(&mut self, task: BedrockTask, window: &mut Window, cx: &mut Context<Self>) {
        window.remove_notification::<BedrockTask>(cx);
        let modal_action = ModalAction::default();
        let (channel, finished) = tokio::sync::oneshot::channel();
        let (is_play, is_stop) = (task == BedrockTask::Play, task == BedrockTask::Stop);
        let takes_long = matches!(
            task,
            BedrockTask::SetUp
                | BedrockTask::InstallRosetta
                | BedrockTask::SignIn
                | BedrockTask::Download { .. }
                | BedrockTask::CopySetup { .. }
        );
        self.data.backend_handle.send(MessageToBackend::RunBedrockTask {
            task,
            modal_action: modal_action.clone(),
            channel,
        });
        if !is_stop {
            self.busy = true;
        }
        if is_play && let Some(bedrock) = &mut self.bedrock {
            match &mut bedrock.game {
                BedrockGame::Mac(BedrockMac { running, .. }) | BedrockGame::Windows { running, .. } => *running = true,
                BedrockGame::Missing | BedrockGame::Unavailable => {},
            }
        } else if takes_long {
            // Only shows the progress. The answer below says how it went.
            crate::modals::generic::show_notification(window, cx, t::bedrock::failed().into(), modal_action);
        }
        cx.notify();

        // The game can close long after leaving this page.
        let page = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let Ok(result) = finished.await else { return };
                _ = cx.update(|window, cx| {
                    if let Err(err) = result {
                        let title = if is_play {
                            t::bedrock::play_failed()
                        } else {
                            t::bedrock::failed()
                        };
                        window.push_notification(
                            Notification::new()
                                .id::<BedrockTask>()
                                .with_type(NotificationType::Error)
                                .title(title)
                                .message(SharedString::from(err))
                                .autohide(false),
                            cx,
                        );
                    }
                    _ = page.update(cx, |page, cx| {
                        if !is_stop {
                            page.busy = false;
                        }
                        page.load(cx);
                        page.find_versions(cx);
                    });
                });
            })
            .detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(files))) = picked.await else { return };
            let name = files
                .first()
                .and_then(|file| file.file_name())
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let Ok(added) = page.update(cx, |page, cx| {
                page.busy = true;
                cx.notify();
                let (channel, added) = tokio::sync::oneshot::channel();
                page.data.backend_handle.send(MessageToBackend::AddBedrockPacks { files, channel });
                added
            }) else {
                return;
            };
            let Ok(added) = added.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match added.and_then(|added| crate::modals::bedrock_install::open_files(added, &name)) {
                    Ok(text) => window.push_notification((NotificationType::Success, SharedString::from(text)), cx),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.busy = false;
                page.load(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, pack: &BedrockPack, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let (channel, deleted) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::DeleteBedrockPack {
            path: pack.path.clone(),
            channel,
        });
        let name = pack.name.clone();
        cx.spawn_in(window, async move |page, cx| {
            let Ok(deleted) = deleted.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match deleted {
                    Ok(()) => window.push_notification(
                        (NotificationType::Info, SharedString::from(t::bedrock::deleted(&name))),
                        cx,
                    ),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.busy = false;
                page.load(cx);
            });
        })
        .detach();
    }

    fn find_button(&self) -> PxButton {
        PxButton::new("find-packs")
            .icon(PandoraIcon::Search)
            .label(t::bedrock::find())
            .on_click(|_, window, cx| {
                crate::root::switch_page(PageType::BedrockBrowse, &[PageType::Library, PageType::Bedrock], window, cx)
            })
    }

    fn add_button(&self, cx: &mut Context<Self>) -> PxButton {
        PxButton::new("add-pack")
            .icon(PandoraIcon::Plus)
            .label(t::bedrock::add())
            .disabled(!self.can_change())
            .on_click(cx.listener(|page, _, window, cx| page.add(window, cx)))
    }

    fn folder_button(&self, folder: &Path) -> PxButton {
        let folder = self
            .bedrock
            .as_ref()
            .and_then(|bedrock| bedrock.folder.clone())
            .unwrap_or_else(|| folder.to_path_buf());
        PxButton::new("bedrock-folder")
            .ghost()
            .icon(PandoraIcon::FolderOpen)
            .label(t::bedrock::open_folder())
            .on_click(move |_, window, cx| crate::open_folder(&folder, window, cx))
    }

    /// Chooses an instance, which has its own worlds and packs.
    fn render_setups(&self, mac: &BedrockMac, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let page = cx.entity();
        let (setups, used) = (mac.setups.clone(), mac.setup.clone());
        let name = setups
            .iter()
            .find(|setup| setup.id == used)
            .map(|setup| setup.name.clone())
            .unwrap_or_default();
        let is_default = &*used == BedrockSetup::DEFAULT;
        let can_change = !self.busy && !mac.busy && !mac.running;
        Button::new("bedrock-setups")
            .label(SharedString::from(t::bedrock::instance(&name).to_string()))
            .icon(PandoraIcon::ChevronDown)
            .pixel(PxButtonKind::Secondary)
            .dropdown_menu(move |menu, window, _| {
                let item = |label: SharedString,
                            on_click: fn(&mut BedrockPage, Arc<str>, &mut Window, &mut Context<BedrockPage>),
                            value: &Arc<str>| {
                    let value = value.clone();
                    PopupMenuItem::new(label).on_click(
                        window
                            .listener_for(&page, move |page, _, window, cx| on_click(page, value.clone(), window, cx)),
                    )
                };
                let menu = setups
                    .iter()
                    .fold(menu, |menu, setup| {
                        menu.item(
                            item(
                                setup.name.clone().into(),
                                |page, id, window, cx| page.run(BedrockTask::UseSetup { id }, window, cx),
                                &setup.id,
                            )
                            .checked(setup.id == used)
                            .disabled(!can_change),
                        )
                    })
                    .separator()
                    .item(
                        item(
                            t::bedrock::new_instance().into(),
                            |_, _, window, cx| {
                                ask_setup_name(
                                    t::bedrock::new_instance(),
                                    "",
                                    |name| BedrockTask::NewSetup { name },
                                    window,
                                    cx,
                                );
                            },
                            &name,
                        )
                        .disabled(!can_change),
                    )
                    .item(
                        item(
                            t::bedrock::copy_instance().into(),
                            |_, name, window, cx| {
                                ask_setup_name(
                                    t::bedrock::copy_instance(),
                                    &t::bedrock::copy_of(&name).to_string(),
                                    |name| BedrockTask::CopySetup { name },
                                    window,
                                    cx,
                                );
                            },
                            &name,
                        )
                        .disabled(!can_change),
                    );
                if is_default {
                    return menu;
                }
                menu.item(
                    item(
                        t::bedrock::rename_instance().into(),
                        |_, name, window, cx| {
                            ask_setup_name(
                                t::bedrock::rename_instance(),
                                &name,
                                |name| BedrockTask::RenameSetup { name },
                                window,
                                cx,
                            );
                        },
                        &name,
                    )
                    .disabled(!can_change),
                )
                .item(
                    item(
                        t::bedrock::remove_instance().into(),
                        |_, name, window, cx| {
                            let page = cx.entity();
                            let title = t::bedrock::remove_title(&name).to_string().into();
                            dialogs::confirm(
                                title,
                                t::bedrock::remove_text(),
                                t::bedrock::remove_instance(),
                                window,
                                cx,
                                move |window, cx| {
                                    page.update(cx, |page, cx| page.run(BedrockTask::RemoveSetup, window, cx));
                                },
                            );
                        },
                        &name,
                    )
                    .disabled(!can_change),
                )
            })
    }

    fn render_sync(&self, bedrock: &Bedrock, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let folder = bedrock.sync_folder.as_ref().map(|folder| folder.to_string_lossy().into_owned());
        let is_default = !matches!(&bedrock.game, BedrockGame::Mac(mac) if &*mac.setup != BedrockSetup::DEFAULT);
        let about = match &folder {
            Some(folder) => t::bedrock::synced_with(folder).to_string(),
            None if bedrock.can_sync_automatically => t::bedrock::sync_is_off().to_string(),
            None => t::bedrock::sync_about().to_string(),
        };
        let can_sync = self.can_change();
        let pick = PxButton::new("bedrock-sync-folder")
            .disabled(!can_sync)
            .on_click(cx.listener(|page, _, _, cx| page.pick_sync_folder(cx)));
        v_flex()
            .gap(token_px("space-3", 12.0, cx))
            .child(self.heading(t::bedrock::sync(), cx))
            .child(div().text_color(muted).child(about))
            .when(!is_default, |this| {
                this.child(div().text_color(muted).child(t::bedrock::only_default_synced()))
            })
            .child(match folder {
                None if bedrock.can_sync_automatically => h_flex()
                    .gap_2()
                    .child(
                        PxButton::new("bedrock-sync-on")
                            .label(t::bedrock::sync_on())
                            .disabled(!can_sync)
                            .on_click(cx.listener(|page, _, _, cx| page.sync(Some(BedrockSyncWith::Automatic), cx))),
                    )
                    .child(pick.ghost().label(t::bedrock::choose_folder())),
                None => h_flex().child(pick.label(t::bedrock::choose_folder())),
                Some(_) => h_flex()
                    .gap_2()
                    .child(
                        PxButton::new("bedrock-sync-now")
                            .label(t::bedrock::sync_now())
                            .disabled(!can_sync || !is_default)
                            .on_click(cx.listener(|page, _, _, cx| page.sync(None, cx))),
                    )
                    .child(pick.ghost().label(t::bedrock::other_folder()))
                    .child(
                        PxButton::new("bedrock-sync-off")
                            .ghost()
                            .label(t::bedrock::sync_off())
                            .disabled(!can_sync)
                            .on_click(cx.listener(|page, _, _, cx| page.sync(Some(BedrockSyncWith::Nothing), cx))),
                    ),
            })
    }

    fn heading(&self, title: &'static str, cx: &App) -> Div {
        div()
            .pt(token_px("space-3", 12.0, cx))
            .font_family(display_font(cx))
            .text_size(px(18.0))
            .line_height(px(22.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(title)
    }

    /// The worlds and packs, and what syncs them.
    fn render_contents(&self, bedrock: &Bedrock, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let colors = || FrameColors {
            fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
            border: Some(token_color("border", cx).unwrap_or(theme.border)),
            bevel_top: token_color("bevel-light", cx),
            bevel_bottom: None,
        };
        let (world_colors, pack_colors) = (colors(), colors());
        let (worlds, packs) = (&bedrock.worlds, &bedrock.packs);
        let about = |text: &'static str| div().text_color(muted).child(text);
        let world_rows = worlds.iter().enumerate().fold(v_flex(), |rows, (index, world)| {
            rows.child(self.render_world(index, world, index + 1 == worlds.len(), cx))
        });
        let pack_rows = packs.iter().enumerate().fold(v_flex(), |rows, (index, pack)| {
            rows.child(self.render_pack(index, pack, index + 1 == packs.len(), cx))
        });

        v_flex()
            .gap(token_px("space-4", 16.0, cx))
            .child(self.heading(t::bedrock::worlds(), cx))
            .map(|this| {
                if worlds.is_empty() {
                    this.child(about(t::bedrock::no_worlds()))
                } else {
                    this.child(Frame::new(world_colors).large().render("bedrock-worlds", world_rows, cx))
                }
            })
            .child(self.heading(t::bedrock::addons(), cx))
            .child(about(if packs.is_empty() {
                t::bedrock::none()
            } else {
                t::bedrock::turn_on()
            }))
            .child(h_flex().gap_2().child(self.find_button()).child(self.add_button(cx)))
            .when(!packs.is_empty(), |this| {
                this.child(Frame::new(pack_colors).large().render("bedrock-packs", pack_rows, cx))
            })
            .child(self.render_sync(bedrock, cx))
    }

    fn render_world(
        &self,
        index: usize,
        world: &BedrockWorld,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let radius = theme.radius;
        let art = match world.icon.clone() {
            Some(icon) => png_render_cache::render_with_transform(
                icon,
                png_render_cache::ImageTransformation::ResizeToWidth { width: 128 },
                cx,
            )
            .w(px(64.0))
            .h(px(36.0))
            .rounded(radius)
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
            None => Icon::new(PandoraIcon::Globe)
                .size(if is_pixel(cx) { px(24.0) } else { px(16.0) })
                .into_any_element(),
        };
        let played = DateTime::from_timestamp(world.played, 0)
            .map(|date| date.with_timezone(&Local).format("%d/%m/%Y %H:%M").to_string())
            .unwrap_or_default();
        let opened = world.clone();
        h_flex()
            .w_full()
            .gap(token_px("space-3", 12.0, cx))
            .px(px(14.0))
            .py(px(10.0))
            .when(!is_last, |this| this.border_b(border_width).border_color(border))
            .child(
                div()
                    .w(px(64.0))
                    .h(px(36.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .rounded(radius)
                    .bg(token_color("bg-active", cx).unwrap_or(cx.theme().muted))
                    .text_color(muted)
                    .child(art),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(world.name.clone())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(muted)
                            .child(format!("{played} · {}", format_size(world.size))),
                    ),
            )
            .child(
                PxButton::new(("open-world", index)).ghost().label(t::bedrock::manage()).on_click(
                    cx.listener(move |_, _, window, cx| dialogs::open_world(cx.entity(), &opened, window, cx)),
                ),
            )
    }

    /// Everything on a Mac, except for the title.
    fn render_mac(&self, mac: &BedrockMac, contents: Div, cx: &mut Context<Self>) -> Div {
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let about = |text: SharedString| div().text_color(muted).child(text);
        let busy = self.busy || mac.busy;
        let task =
            |id: &'static str, icon: PandoraIcon, label: SharedString, task: BedrockTask, cx: &mut Context<Self>| {
                PxButton::new(id)
                    .icon(icon)
                    .label(label)
                    .disabled(busy)
                    .on_click(cx.listener(move |page, _, window, cx| page.run(task.clone(), window, cx)))
            };
        let content = v_flex()
            .gap(token_px("space-4", 16.0, cx))
            .when(mac.setups.len() > 1 || mac.step == BedrockMacStep::Ready, |this| {
                this.child(h_flex().child(self.render_setups(mac, cx)))
            });

        match &mac.step {
            BedrockMacStep::SetUp => content
                .child(about(t::bedrock::mac_set_up().into()))
                .child(about(t::bedrock::mac_set_up_size().into()))
                .child(
                    h_flex().child(
                        task(
                            "bedrock-set-up",
                            PandoraIcon::Download,
                            t::bedrock::set_up().into(),
                            BedrockTask::SetUp,
                            cx,
                        )
                        .primary(),
                    ),
                ),
            BedrockMacStep::Rosetta => content.child(about(t::bedrock::mac_rosetta().into())).child(
                h_flex()
                    .gap_2()
                    .child(
                        task(
                            "bedrock-rosetta",
                            PandoraIcon::Download,
                            t::bedrock::rosetta_install().into(),
                            BedrockTask::InstallRosetta,
                            cx,
                        )
                        .primary(),
                    )
                    .child(
                        PxButton::new("rosetta-license")
                            .ghost()
                            .icon(PandoraIcon::ExternalLink)
                            .label(t::bedrock::rosetta_license())
                            .on_click(|_, _, cx| cx.open_url(ROSETTA_LICENSE)),
                    ),
            ),
            BedrockMacStep::SignIn => content.child(about(t::bedrock::mac_sign_in().into())).child(
                h_flex().child(
                    task(
                        "bedrock-sign-in",
                        PandoraIcon::User,
                        t::bedrock::sign_in().into(),
                        BedrockTask::SignIn,
                        cx,
                    )
                    .primary(),
                ),
            ),
            BedrockMacStep::Download => content.child(about(t::bedrock::mac_download().into())).child(
                h_flex().child(
                    task(
                        "bedrock-download",
                        PandoraIcon::Download,
                        t::bedrock::download().into(),
                        BedrockTask::Download { version: None },
                        cx,
                    )
                    .primary(),
                ),
            ),
            BedrockMacStep::Failed(err) => content.child(about(SharedString::new(err.clone()))).child(
                h_flex().child(
                    PxButton::new("bedrock-again")
                        .primary()
                        .icon(PandoraIcon::RefreshCcw)
                        .label(t::bedrock::try_again())
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.bedrock = None;
                            page.load(cx);
                            cx.notify();
                        })),
                ),
            ),
            BedrockMacStep::Ready => {
                let version = mac.version.as_deref().unwrap_or_default();
                let version = match &mac.account {
                    Some(account) => t::bedrock::version_and_account(version, account),
                    None => t::bedrock::version(version),
                };
                let play = if mac.running {
                    PxButton::new("stop-bedrock")
                        .danger()
                        .icon(PandoraIcon::Close)
                        .label(t::shell::stop())
                        .on_click(cx.listener(|page, _, window, cx| page.run(BedrockTask::Stop, window, cx)))
                } else {
                    task("play-bedrock", PandoraIcon::Play, t::shell::play().into(), BedrockTask::Play, cx).primary()
                };
                let other_versions = mac
                    .other_versions
                    .iter()
                    .enumerate()
                    .map(|(index, (version, folder))| {
                        let (used, deleted) = (
                            BedrockTask::UseVersion {
                                version: version.clone(),
                            },
                            BedrockTask::DeleteVersion { folder: folder.clone() },
                        );
                        h_flex()
                            .gap_2()
                            .child(about(t::bedrock::version(version).to_string().into()))
                            .child(
                                PxButton::new(("use-version", index))
                                    .ghost()
                                    .label(t::bedrock::use_version())
                                    .disabled(busy || mac.running)
                                    .on_click(
                                        cx.listener(move |page, _, window, cx| page.run(used.clone(), window, cx)),
                                    ),
                            )
                            .child(
                                PxButton::new(("delete-version", index))
                                    .ghost()
                                    .icon(PandoraIcon::Trash2)
                                    .label(t::bedrock::delete())
                                    .disabled(busy || mac.running)
                                    .on_click(
                                        cx.listener(move |page, _, window, cx| page.run(deleted.clone(), window, cx)),
                                    ),
                            )
                    })
                    .collect::<Vec<_>>();
                let is_first = self.bedrock.as_ref().is_some_and(|bedrock| bedrock.seconds_played == 0);
                content
                    .child(div().child(SharedString::from(version.to_string())))
                    .when(is_first, |this| this.child(about(t::bedrock::mac_ready().into())))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(play)
                            .when_some(self.versions.update.clone().filter(|_| !mac.running), |this, version| {
                                let label = t::bedrock::update(&version).to_string().into();
                                this.child(task(
                                    "bedrock-update",
                                    PandoraIcon::Download,
                                    label,
                                    BedrockTask::Download { version: Some(version) },
                                    cx,
                                ))
                            })
                            .when(!self.versions.all.is_empty(), |this| {
                                this.child(
                                    PxButton::new("other-versions")
                                        .ghost()
                                        .label(t::bedrock::other_versions())
                                        .disabled(busy || mac.running)
                                        .on_click(cx.listener(|_, _, window, cx| {
                                            dialogs::open_versions(cx.entity(), window, cx)
                                        })),
                                )
                            })
                            .when_some(mac.packs.as_deref().filter(|folder| folder.is_dir()), |this, folder| {
                                this.child(self.folder_button(folder))
                            })
                            .when_some(mac.app.clone(), |this, app| {
                                this.child(
                                    PxButton::new("open-blockintosh")
                                        .ghost()
                                        .icon(PandoraIcon::Settings)
                                        .label(t::bedrock::open_blockintosh())
                                        .on_click(move |_, window, cx| {
                                            show_error(open::that_detached(&app), window, cx)
                                        }),
                                )
                            }),
                    )
                    .children(other_versions)
                    .child(contents)
            },
        }
    }

    fn render_pack(
        &self,
        index: usize,
        pack: &BedrockPack,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let art_bg = token_color("bg-active", cx).unwrap_or(theme.muted);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let radius = theme.radius;
        let art = match pack.icon.clone() {
            Some(icon) => png_render_cache::render_with_transform(
                icon,
                png_render_cache::ImageTransformation::Resize { width: 32, height: 32 },
                cx,
            )
            .size(px(32.0))
            .rounded(radius)
            .into_any_element(),
            None => Icon::new(PandoraIcon::Box)
                .size(if is_pixel(cx) { px(24.0) } else { px(16.0) })
                .into_any_element(),
        };
        let kind = match pack.kind {
            BedrockPackKind::Behavior => t::bedrock::behavior(),
            BedrockPackKind::Resources => t::bedrock::resources(),
            BedrockPackKind::Skins => t::bedrock::skins(),
        };
        let deleted = pack.clone();
        h_flex()
            .w_full()
            .gap(token_px("space-3", 12.0, cx))
            .px(px(14.0))
            .py(px(10.0))
            .when(!is_last, |this| this.border_b(border_width).border_color(border))
            .child(
                div()
                    .size(px(32.0))
                    .flex_none()
                    .rounded(radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(art_bg)
                    .text_color(muted)
                    .child(art),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(pack.name.clone())),
                    )
                    .child(div().truncate().text_sm().text_color(muted).child(format!(
                        "{kind} · {} · {}",
                        pack.version,
                        format_size(pack.size)
                    ))),
            )
            .child(
                PxButton::new(("delete-pack", index))
                    .ghost()
                    .icon(PandoraIcon::Trash2)
                    .disabled(!self.can_change())
                    .on_click(cx.listener(move |page, _, window, cx| page.delete(&deleted, window, cx))),
            )
    }
}

fn ask_setup_name(
    title: &'static str,
    name: &str,
    task: fn(Arc<str>) -> BedrockTask,
    window: &mut Window,
    cx: &mut Context<BedrockPage>,
) {
    let page = cx.entity();
    dialogs::ask_name(title, name, MAX_SETUP_NAME, window, cx, move |name, window, cx| {
        page.update(cx, |page, cx| page.run(task(name), window, cx));
    });
}

fn show_error(result: std::io::Result<()>, window: &mut Window, cx: &mut App) {
    if let Err(err) = result {
        window
            .push_notification((NotificationType::Error, SharedString::from(t::bedrock::error(&err.to_string()))), cx);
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
        let content = v_flex()
            .p(token_px("space-6", 32.0, cx))
            .gap(token_px("space-4", 16.0, cx))
            .max_w(px(720.0))
            .child(
                div()
                    .font_family(display_font(cx))
                    .text_size(px(26.0))
                    .line_height(px(30.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t::bedrock::title()),
            );
        let about = |text: &'static str| div().text_color(muted).child(text);
        let Some(bedrock) = &self.bedrock else {
            return content.child(about(t::bedrock::loading()));
        };
        let contents = self.render_contents(bedrock, cx);
        let (hours, minutes) = (bedrock.seconds_played / 3600, bedrock.seconds_played / 60 % 60);
        let content = content.when(hours + minutes > 0, |this| {
            this.child(
                div()
                    .text_color(muted)
                    .child(t::bedrock::played(hours as usize, minutes as usize).to_string()),
            )
        });

        match &bedrock.game {
            BedrockGame::Unavailable => content.child(about(t::bedrock::unavailable())),
            BedrockGame::Missing => content.child(about(t::bedrock::windows_missing())).child(
                h_flex().child(
                    PxButton::new("get-bedrock")
                        .primary()
                        .icon(PandoraIcon::ExternalLink)
                        .label(t::bedrock::get_windows())
                        .on_click(|_, _, cx| cx.open_url(GET_WINDOWS)),
                ),
            ),
            BedrockGame::Mac(mac) => content.child(self.render_mac(mac, contents, cx)),
            BedrockGame::Windows { folder, running } => content
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            PxButton::new("play-bedrock")
                                .primary()
                                .icon(PandoraIcon::Play)
                                .disabled(self.busy || *running)
                                .label(if *running {
                                    t::bedrock::is_open()
                                } else {
                                    t::shell::play()
                                })
                                .on_click(cx.listener(|page, _, window, cx| page.run(BedrockTask::Play, window, cx))),
                        )
                        .child(self.folder_button(folder)),
                )
                .child(contents),
        }
    }
}
