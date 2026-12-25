//! The dialogs of the Bedrock page.

use std::{path::Path, sync::Arc};

use bridge::bedrock::{BedrockTask, BedrockWorld, BedrockWorldChange};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt, h_flex,
    input::{Input, InputState},
    spinner::Spinner,
    v_flex,
};

use crate::{
    component::{pixel::display_font, pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField},
    icon::PandoraIcon,
    modals::world::format_size,
    pages::bedrock_page::BedrockPage,
};

/// Asks for a name of at most `max_length` characters, starting with `name`.
pub fn ask_name(
    title: &'static str,
    name: &str,
    max_length: usize,
    window: &mut Window,
    cx: &mut App,
    on_name: impl Fn(Arc<str>, &mut Window, &mut App) + 'static,
) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(name.to_string()));
    let (on_name, field) = (std::rc::Rc::new(on_name), input.clone());
    window.open_dialog(cx, move |dialog, _, cx| {
        let name = input.read(cx).value().trim().to_string();
        let is_ok = (1..=max_length).contains(&name.chars().count());
        let on_name = on_name.clone();
        let save = std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
            if is_ok {
                window.close_dialog(cx);
                on_name(name.as_str().into(), window, cx);
            }
        });
        let on_enter = save.clone();
        dialog
            .pixel_title(title, cx)
            .line_height(rems(1.25))
            .submit_on_enter(&input, move |window, cx| on_enter(window, cx))
            .child(
                h_flex().gap_2().child(Input::new(&input).pixel_field(cx)).child(
                    PxButton::new("bedrock-name-ok")
                        .primary()
                        .label(t::bedrock::save())
                        .disabled(!is_ok)
                        .on_click(move |_, window, cx| save(window, cx)),
                ),
            )
    });
    field.update(cx, |input, cx| input.focus(window, cx));
}

pub fn confirm(
    title: SharedString,
    text: &'static str,
    label: &'static str,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = std::rc::Rc::new(on_confirm);
    window.open_dialog(cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        dialog.pixel_title(title.clone(), cx).line_height(rems(1.25)).child(
            v_flex().gap_4().child(div().text_color(cx.theme().muted_foreground).child(text)).child(
                h_flex()
                    .justify_end()
                    .child(PxButton::new("bedrock-confirm").danger().label(label).on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        on_confirm(window, cx);
                    })),
            ),
        )
    });
}

/// Every version that can be downloaded.
pub fn open_versions(page: Entity<BedrockPage>, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let versions = page.read(cx).missing_versions();
        let page = page.clone();
        let list = uniform_list("bedrock-versions", versions.len(), move |range, _, _| {
            range
                .map(|index| {
                    let (page, version) = (page.clone(), versions[index].clone());
                    h_flex()
                        .w_full()
                        .h_10()
                        .gap_2()
                        .pr_4()
                        .child(div().flex_1().child(SharedString::from(version.clone())))
                        .child(
                            PxButton::new(("download-version", index))
                                .ghost()
                                .icon(PandoraIcon::Download)
                                .label(t::bedrock::download_version())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    page.update(cx, |page, cx| {
                                        page.run(
                                            BedrockTask::Download {
                                                version: Some(version.clone()),
                                            },
                                            window,
                                            cx,
                                        )
                                    });
                                }),
                        )
                })
                .collect()
        });
        dialog.pixel_title(t::bedrock::other_versions(), cx).line_height(rems(1.25)).child(
            v_flex()
                .gap_3()
                .child(div().text_color(cx.theme().muted_foreground).child(t::bedrock::versions_hint()))
                .child(list.h(px(320.0))),
        )
    });
}

struct WorldDialog {
    page: Entity<BedrockPage>,
    path: Arc<str>,
}

pub fn open_world(page: Entity<BedrockPage>, world: &BedrockWorld, window: &mut Window, cx: &mut App) {
    let path = world.path.clone();
    let view = cx.new(|cx| {
        cx.observe(&page, |_, _, cx| cx.notify()).detach();
        WorldDialog { page, path }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = view
            .read(cx)
            .world(cx)
            .map(|world| world.name.clone().into())
            .unwrap_or(SharedString::default());
        dialog.pixel_title(title, cx).line_height(rems(1.25)).child(view.clone())
    });
}

impl WorldDialog {
    fn world<'a>(&self, cx: &'a App) -> Option<&'a BedrockWorld> {
        self.page.read(cx).world(&self.path)
    }

    fn button(&self, id: impl Into<ElementId>, change: BedrockWorldChange, cx: &App) -> PxButton {
        let (page, path) = (self.page.clone(), self.path.clone());
        let closes = matches!(change, BedrockWorldChange::Delete);
        PxButton::new(id)
            .disabled(!self.page.read(cx).can_change())
            .on_click(move |_, window, cx| {
                if closes {
                    window.close_dialog(cx);
                }
                page.update(cx, |page, cx| page.change_world(path.clone(), change.clone(), window, cx));
            })
    }
}

impl Render for WorldDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(world) = self.world(cx).cloned() else {
            return v_flex().text_color(muted).child(t::bedrock::world_gone());
        };
        let can_change = self.page.read(cx).can_change();
        let (page, path, name) = (self.page.clone(), self.path.clone(), world.name.clone());
        let rename = PxButton::new("rename-world").label(t::bedrock::rename()).disabled(!can_change).on_click(
            move |_, window, cx| {
                let (page, path) = (page.clone(), path.clone());
                ask_name(t::bedrock::rename_world(), &name, 100, window, cx, move |name, window, cx| {
                    page.update(cx, |page, cx| {
                        page.change_world(path.clone(), BedrockWorldChange::Rename { name }, window, cx)
                    });
                });
            },
        );
        let (page, path, name) = (self.page.clone(), self.path.clone(), world.name.clone());
        let export = PxButton::new("export-world").label(t::bedrock::export()).disabled(!can_change).on_click(
            move |_, window, cx| {
                let dirs = directories::UserDirs::new();
                let folder = dirs.as_ref().and_then(directories::UserDirs::desktop_dir).unwrap_or(Path::new("."));
                let name = name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
                let picked = cx.prompt_for_new_path(folder, Some(&format!("{name}.mcworld")));
                let (page, path) = (page.clone(), path.clone());
                window
                    .spawn(cx, async move |cx| {
                        let Ok(Ok(Some(to))) = picked.await else { return };
                        _ = cx.update(|window, cx| {
                            page.update(cx, |page, cx| {
                                page.change_world(path, BedrockWorldChange::Export { to }, window, cx)
                            })
                        });
                    })
                    .detach();
            },
        );

        let backups = world
            .backups
            .iter()
            .enumerate()
            .map(|(index, backup)| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().child(backup.date.clone()))
                    .child(div().text_color(muted).child(format_size(backup.size)))
                    .child(
                        self.button(
                            ("restore-backup", index),
                            BedrockWorldChange::Restore {
                                backup: backup.filename.clone(),
                            },
                            cx,
                        )
                        .label(t::world::restore()),
                    )
                    .child(
                        self.button(
                            ("delete-backup", index),
                            BedrockWorldChange::DeleteBackup {
                                backup: backup.filename.clone(),
                            },
                            cx,
                        )
                        .ghost()
                        .icon(PandoraIcon::Trash2),
                    )
            })
            .collect::<Vec<_>>();
        let hint = if backups.is_empty() {
            t::bedrock::no_backups()
        } else {
            t::bedrock::backups_hint()
        };

        v_flex()
            .w_full()
            .gap_4()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(rename)
                    .child(self.button("copy-world", BedrockWorldChange::Copy, cx).label(t::bedrock::copy()))
                    .child(export)
                    .child(
                        self.button("delete-world", BedrockWorldChange::Delete, cx)
                            .danger()
                            .label(t::bedrock::delete()),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(div().font_family(display_font(cx)).child(t::world::backups()))
                    .child(div().text_color(muted).child(hint))
                    .child(
                        v_flex()
                            .id("bedrock-backups")
                            .max_h_40()
                            .overflow_y_scroll()
                            .gap_1()
                            .pr_2()
                            .children(backups),
                    )
                    .child(h_flex().pt_1().child(
                        self.button("back-up-world", BedrockWorldChange::BackUp, cx).label(t::world::back_up()),
                    )),
            )
            .when(self.page.read(cx).is_running(), |this| {
                this.child(div().text_color(muted).child(t::world::running()))
            })
            .when(self.page.read(cx).is_changing_world(), |this| {
                this.child(h_flex().gap_2().text_color(muted).child(Spinner::new()).child(t::bedrock::working()))
            })
    }
}
