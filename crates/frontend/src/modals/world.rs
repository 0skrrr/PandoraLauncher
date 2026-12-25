//! A world's size, data packs, backups and unexplored chunks, and the mods it needs.

use bridge::{
    handle::BackendHandle,
    instance::{InstanceStatus, InstanceWorldSummary},
    message::MessageToBackend,
    safe_path::SafePath,
    worlds::{DataPackState, WorldChange, WorldExtras, WorldScan},
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, spinner::Spinner, v_flex};

use crate::{
    component::{pixel::display_font, pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_toggle::PxToggle},
    entity::instance::InstanceEntry,
    icon::PandoraIcon,
};

struct WorldDetails {
    instance: Entity<InstanceEntry>,
    world: SafePath,
    backend_handle: BackendHandle,
    scan: Option<Result<WorldScan, SharedString>>,
    extras: WorldExtras,
    /// What is happening to the world now.
    busy: Option<&'static str>,
    error: Option<SharedString>,
    /// Scanning stops when this is dropped.
    scan_task: Task<()>,
}

pub fn open(
    instance: Entity<InstanceEntry>,
    world: &InstanceWorldSummary,
    backend_handle: BackendHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(world.title.clone());
    let view = cx.new(|cx| {
        cx.observe(&instance, |_, _, cx| cx.notify()).detach();
        let mut view = WorldDetails {
            instance,
            world: world.relative_path.clone(),
            backend_handle,
            scan: None,
            extras: WorldExtras::default(),
            busy: None,
            error: None,
            scan_task: Task::ready(()),
        };
        view.load(cx);
        view
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.pixel_title(title.clone(), cx).line_height(rems(1.25)).child(view.clone())
    });
}

pub fn format_size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let units = ["kB", "MB", "GB", "TB"];
    let mut size = bytes as f64 / 1000.0;
    let mut unit = 0;
    while size >= 999.5 && unit + 1 < units.len() {
        size /= 1000.0;
        unit += 1;
    }
    let decimals = if size < 9.95 && unit > 0 { 1 } else { 0 };
    format!("{size:.decimals$} {}", units[unit])
}

impl WorldDetails {
    fn load(&mut self, cx: &mut Context<Self>) {
        let id = self.instance.read(cx).id;
        self.scan = None;
        let (channel, scan) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::ScanWorld {
            id,
            world: self.world.clone(),
            channel,
        });
        self.scan_task = cx.spawn(async move |view, cx| {
            let Ok(scan) = scan.await else { return };
            _ = view.update(cx, |view, cx| {
                view.scan = Some(scan.map_err(SharedString::from));
                cx.notify();
            });
        });
        self.load_extras(cx);
    }

    fn load_extras(&self, cx: &mut Context<Self>) {
        let (channel, extras) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::LoadWorldExtras {
            id: self.instance.read(cx).id,
            world: self.world.clone(),
            channel,
        });
        cx.spawn(async move |view, cx| {
            let Ok(extras) = extras.await else { return };
            _ = view.update(cx, |view, cx| {
                view.extras = extras;
                cx.notify();
            });
        })
        .detach();
    }

    fn change(&mut self, change: WorldChange, busy: &'static str, cx: &mut Context<Self>) {
        let changes_world = matches!(change, WorldChange::Restore { .. } | WorldChange::Trim);
        if changes_world {
            self.scan_task = Task::ready(());
        }
        let (channel, result) = tokio::sync::oneshot::channel();
        self.backend_handle.send(MessageToBackend::ChangeWorld {
            id: self.instance.read(cx).id,
            world: self.world.clone(),
            change,
            channel,
        });
        self.busy = Some(busy);
        self.error = None;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = result.await;
            _ = view.update(cx, |view, cx| {
                view.busy = None;
                view.error = result.ok().and_then(Result::err).map(SharedString::from);
                if changes_world {
                    view.load(cx);
                } else {
                    view.load_extras(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn can_change(&self, cx: &App) -> bool {
        self.busy.is_none() && self.instance.read(cx).status == InstanceStatus::NotRunning
    }

    fn change_button(
        &self,
        id: impl Into<ElementId>,
        change: WorldChange,
        busy: &'static str,
        cx: &mut Context<Self>,
    ) -> PxButton {
        PxButton::new(id)
            .disabled(!self.can_change(cx))
            .on_click(cx.listener(move |view, _, _, cx| view.change(change.clone(), busy, cx)))
    }

    fn add_data_packs(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let files = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t::world::add_data_pack().into()),
        });
        cx.spawn(async move |view, cx| {
            let result = files.await;
            _ = view.update(cx, |view, cx| match result {
                Ok(Ok(Some(files))) => view.change(WorldChange::AddDataPacks { files }, t::world::adding(), cx),
                Ok(Err(error)) => {
                    view.error = Some(error.to_string().into());
                    cx.notify();
                },
                Ok(Ok(None)) | Err(_) => {},
            });
        })
        .detach();
    }

    fn render_data_packs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let can_change = self.can_change(cx);
        let version = self.instance.read(cx).configuration.minecraft_version;
        let rows = self
            .extras
            .data_packs
            .iter()
            .enumerate()
            .map(|(index, pack)| {
                let switch = WorldChange::SwitchDataPack {
                    name: pack.name.clone(),
                };
                let delete = self.change_button(
                    ("delete-data-pack", index),
                    WorldChange::DeleteDataPack {
                        name: pack.name.clone(),
                    },
                    t::world::deleting(),
                    cx,
                );
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(pack.name.trim_end_matches(".zip").to_string())),
                    )
                    .map(|row| match pack.state {
                        DataPackState::OffInGame => row.child(div().text_color(muted).child(t::world::off_in_game())),
                        state => row.child(
                            PxToggle::new(("switch-data-pack", index))
                                .checked(state == DataPackState::On)
                                .disabled(!can_change)
                                .on_click(cx.listener(move |view, _: &bool, _, cx| {
                                    view.change(switch.clone(), t::world::switching(), cx)
                                })),
                        ),
                    })
                    .child(delete.ghost().icon(PandoraIcon::Trash2))
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .gap_1()
            .child(div().font_family(display_font(cx)).child(t::world::data_packs()))
            .when(rows.is_empty(), |this| {
                this.child(div().text_color(muted).child(t::world::no_data_packs()))
            })
            .child(v_flex().id("data-packs").max_h_40().overflow_y_scroll().gap_1().pr_2().children(rows))
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .child(
                        PxButton::new("add-data-pack")
                            .disabled(!can_change)
                            .label(t::world::add_data_pack())
                            .on_click(cx.listener(Self::add_data_packs)),
                    )
                    .child(PxButton::new("find-data-packs").ghost().label(t::world::find_data_packs()).on_click(
                        move |_, _, cx| {
                            cx.open_url(&format!("https://modrinth.com/datapacks?v={version}"));
                        },
                    )),
            )
    }
}

impl Render for WorldDetails {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger, warning) = (cx.theme().muted_foreground, cx.theme().danger, cx.theme().warning);
        let font = display_font(cx);
        let section =
            |title: &'static str| v_flex().w_full().gap_1().child(div().font_family(font.clone()).child(title));
        let hint = |text: SharedString| div().text_color(muted).child(text);
        let working = |text: &'static str| h_flex().gap_2().text_color(muted).child(Spinner::new()).child(text);

        let content = v_flex().w_full().gap_4();
        let content = match &self.scan {
            None if self.busy.is_none() => content.child(working(t::world::scanning())),
            None => content,
            Some(Err(error)) => content.child(div().text_color(danger).child(error.clone())),
            Some(Ok(scan)) => {
                let mods = section(t::world::mods());
                let mods = if scan.mods.is_empty() {
                    mods.child(hint(t::world::no_mods().into()))
                } else {
                    mods.child(v_flex().id("world-mods").max_h_40().overflow_y_scroll().pr_2().children(
                        scan.mods.iter().map(|needed| {
                            let row = h_flex().w_full().gap_3().justify_between();
                            match &needed.installed {
                                Some(name) => row.child(SharedString::from(name.clone())),
                                None => row
                                    .child(needed.id.clone())
                                    .child(div().text_color(warning).child(t::world::not_installed())),
                            }
                        }),
                    ))
                };
                let unexplored = section(t::world::unexplored());
                let unexplored = if scan.unvisited == 0 {
                    unexplored.child(hint(t::world::nothing_unexplored().into()))
                } else {
                    unexplored
                        .child(hint(
                            t::world::unexplored_hint(scan.unvisited, scan.chunks, &format_size(scan.unvisited_size))
                                .into(),
                        ))
                        .child(
                            h_flex().pt_1().child(
                                self.change_button("trim-world", WorldChange::Trim, t::world::trimming(), cx)
                                    .label(t::world::trim()),
                            ),
                        )
                };
                content
                    .child(hint(t::world::size(&format_size(scan.size), scan.chunks).into()))
                    .child(mods)
                    .child(unexplored)
            },
        };

        let backups = self
            .extras
            .backups
            .iter()
            .enumerate()
            .map(|(index, backup)| {
                let restore = self.change_button(
                    ("restore-backup", index),
                    WorldChange::Restore {
                        backup: backup.filename.clone(),
                    },
                    t::world::restoring(),
                    cx,
                );
                let delete = self.change_button(
                    ("delete-backup", index),
                    WorldChange::DeleteBackup {
                        backup: backup.filename.clone(),
                    },
                    t::world::deleting(),
                    cx,
                );
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().child(backup.date.clone()))
                    .child(hint(format_size(backup.size).into()))
                    .child(restore.label(t::world::restore()))
                    .child(delete.ghost().icon(PandoraIcon::Trash2))
            })
            .collect::<Vec<_>>();
        let section = section(t::world::backups())
            .child(hint(
                if backups.is_empty() {
                    t::world::no_backups()
                } else {
                    t::world::backups_hint()
                }
                .into(),
            ))
            .child(
                v_flex()
                    .id("world-backups")
                    .max_h_40()
                    .overflow_y_scroll()
                    .gap_1()
                    .pr_2()
                    .children(backups),
            )
            .child(
                h_flex().pt_1().child(
                    self.change_button("back-up-world", WorldChange::BackUp, t::world::backing_up(), cx)
                        .label(t::world::back_up()),
                ),
            );

        content
            .child(self.render_data_packs(cx))
            .child(section)
            .when(self.instance.read(cx).status != InstanceStatus::NotRunning, |this| {
                this.child(hint(t::world::running().into()))
            })
            .children(self.busy.map(working))
            .children(self.error.clone().map(|error| div().text_color(danger).child(error)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_sizes() {
        for (bytes, text) in [
            (400, "400 B"),
            (81_920, "82 kB"),
            (999_600, "1.0 MB"),
            (52_400_000, "52 MB"),
            (1_234_000_000, "1.2 GB"),
            (9_960_000_000, "10 GB"),
        ] {
            assert_eq!(super::format_size(bytes), text);
        }
    }
}
