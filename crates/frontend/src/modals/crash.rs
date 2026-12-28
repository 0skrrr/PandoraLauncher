//! Shown when a game crashes: the likely cause in plain words, with a button that fixes it.

use std::{path::Path, sync::Arc};

use bridge::{
    crash::{CrashCause, CrashMod, CrashReport},
    instance::{ContentFolder, InstanceContentSummary, InstanceID},
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, WindowExt, h_flex, input::InputState, v_flex};
use schema::{
    instance::{InstanceJvmBinaryConfiguration, InstanceMemoryConfiguration},
    modrinth::ModrinthProjectType,
};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog},
    entity::{DataEntities, instance::InstanceEntry},
    interface_config::InterfaceConfig,
    modals::version_fix,
    pages::instance::instance_page::InstanceSubpageType,
    ui::PageType,
};

/// The mod to search for when the Modrinth page opens next.
struct ModSearch(SharedString);

impl Global for ModSearch {}

/// Fills in the search box of a Modrinth page that was opened to get a missing mod.
/// Returns what was filled in.
pub fn take_mod_search(search: &Entity<InputState>, window: &mut Window, cx: &mut App) -> Arc<str> {
    if !cx.has_global::<ModSearch>() {
        return "".into();
    }
    let ModSearch(id) = cx.remove_global::<ModSearch>();
    search.update(cx, |search, cx| search.set_value(id.clone(), window, cx));
    id.as_str().into()
}

/// The things that aren't mods, although mods can depend on them.
fn special_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "minecraft" => "Minecraft",
        "java" => "Java",
        "fabricloader" => "Fabric Loader",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        _ => return None,
    })
}

struct CrashedInstance {
    id: InstanceID,
    data: DataEntities,
    entry: Entity<InstanceEntry>,
    mods: Option<Arc<[InstanceContentSummary]>>,
}

impl CrashedInstance {
    fn name_of(&self, crash_mod: &CrashMod) -> SharedString {
        if let Some(name) = special_name(&crash_mod.id) {
            return name.into();
        }
        if let Some(name) = &crash_mod.name {
            return name.clone().into();
        }
        self.find(&crash_mod.id)
            .and_then(|summary| summary.content_summary.name.clone())
            .unwrap_or_else(|| crash_mod.id.clone())
            .into()
    }

    fn find(&self, id: &str) -> Option<&InstanceContentSummary> {
        self.mods
            .as_ref()?
            .iter()
            .find(|summary| summary.content_summary.id.as_deref() == Some(id) && !summary.other_version)
    }

    fn find_file(&self, file: &str) -> Option<&InstanceContentSummary> {
        self.mods
            .as_ref()?
            .iter()
            .find(|summary| summary.filename.trim_end_matches(".disabled") == file)
    }

    /// A button that turns off an installed mod. Mods inside another mod's file don't have one.
    fn turn_off(
        &self,
        id: impl Into<ElementId>,
        summary: Option<&InstanceContentSummary>,
        name: SharedString,
    ) -> Option<PxButton> {
        let summary = summary.filter(|summary| summary.can_toggle)?;
        if !summary.enabled {
            return Some(PxButton::new(id).label(t::crash::turned_off(&name)).disabled(true));
        }
        let (instance, content_id, backend_handle) = (self.id, summary.id, self.data.backend_handle.clone());
        Some(PxButton::new(id).label(t::crash::turn_off(&name)).on_click(move |_, _, _| {
            backend_handle.send(MessageToBackend::SetContentEnabled {
                id: instance,
                content_ids: vec![content_id],
                enabled: false,
            });
        }))
    }

    fn turn_off_mod(&self, id: impl Into<ElementId>, crash_mod: &CrashMod) -> Option<PxButton> {
        self.turn_off(id, self.find(&crash_mod.id), self.name_of(crash_mod))
    }

    /// A button that turns on a mod that the instance has.
    fn turn_on_mod(&self, id: impl Into<ElementId>, crash_mod: &CrashMod) -> Option<PxButton> {
        let summary = self.find(&crash_mod.id).filter(|summary| summary.can_toggle)?;
        let name = self.name_of(crash_mod);
        if summary.enabled {
            return Some(PxButton::new(id).label(t::crash::turned_on(&name)).disabled(true));
        }
        let (instance, content_id, backend_handle) = (self.id, summary.id, self.data.backend_handle.clone());
        Some(PxButton::new(id).label(t::crash::turn_on(&name)).on_click(move |_, _, _| {
            backend_handle.send(MessageToBackend::SetContentEnabled {
                id: instance,
                content_ids: vec![content_id],
                enabled: true,
            });
        }))
    }

    fn get_mod(&self, id: impl Into<ElementId>, crash_mod: &CrashMod, cx: &App) -> Option<PxButton> {
        if special_name(&crash_mod.id).is_some() {
            return None;
        }
        let search =
            SharedString::from(crash_mod.name.clone().unwrap_or_else(|| crash_mod.id.replace(['-', '_'], " ").into()));
        let installing_for = Some(self.entry.read(cx).name.clone());
        Some(
            PxButton::new(id)
                .label(t::crash::get_mod(&self.name_of(crash_mod)))
                .on_click(move |_, window, cx| {
                    cx.set_global(ModSearch(search.clone()));
                    InterfaceConfig::get_mut(cx).modrinth_page_project_type = ModrinthProjectType::Mod;
                    window.close_dialog(cx);
                    crate::root::switch_page(
                        PageType::Modrinth {
                            installing_for: installing_for.clone(),
                        },
                        &[],
                        window,
                        cx,
                    );
                }),
        )
    }

    /// The text for a cause, and the buttons that can fix it.
    fn explain(
        &self,
        index: usize,
        cause: &CrashCause,
        report: &CrashReport,
        cx: &App,
    ) -> (SharedString, Vec<PxButton>) {
        let first = ("crash-fix", index * 2);
        let second = ("crash-fix", index * 2 + 1);
        match cause {
            CrashCause::OutOfMemory => {
                (t::crash::out_of_memory().into(), vec![self.more_memory(first, report.memory_max, cx)])
            },
            CrashCause::JavaTooOld { needs, has } => {
                let own_java = self.entry.read(cx).configuration.jvm_binary.as_ref().is_some_and(|java| java.enabled);
                let (id, backend_handle) = (self.id, self.data.backend_handle.clone());
                let button = own_java.then(|| {
                    PxButton::new(first).label(t::crash::use_pandora_java()).on_click(move |_, _, _| {
                        backend_handle.send(MessageToBackend::SetInstanceJvmBinary {
                            id,
                            jvm_binary: InstanceJvmBinaryConfiguration::default(),
                        });
                    })
                });
                (t::crash::java_too_old(*needs, *has).into(), button.into_iter().collect())
            },
            CrashCause::MissingMod { by, needs } if let Some(turn_on) = self.turn_on_mod(first, needs) => (
                t::crash::mod_was_off(&self.name_of(by), &self.name_of(needs)).into(),
                [turn_on].into_iter().chain(self.turn_off_mod(second, by)).collect(),
            ),
            CrashCause::MissingMod { by, needs } => (
                t::crash::missing_mod(&self.name_of(by), &self.name_of(needs)).into(),
                self.get_mod(first, needs, cx).into_iter().chain(self.turn_off_mod(second, by)).collect(),
            ),
            CrashCause::WrongVersion { by, needs, range, has } => (
                t::crash::wrong_version(&self.name_of(by), range, &self.name_of(needs), has).into(),
                self.get_mod(first, needs, cx).into_iter().chain(self.turn_off_mod(second, by)).collect(),
            ),
            CrashCause::Incompatible { a, b, .. } => (
                t::crash::incompatible(&self.name_of(a), &self.name_of(b)).into(),
                self.turn_off_mod(first, a).into_iter().chain(self.turn_off_mod(second, b)).collect(),
            ),
            CrashCause::Duplicate { id, files } => {
                let name = self.name_of(&CrashMod {
                    id: id.clone(),
                    name: None,
                });
                // Keeps the last file, which is the newer one when only the version in the name differs.
                let buttons = files
                    .iter()
                    .rev()
                    .skip(1)
                    .enumerate()
                    .filter_map(|(n, file)| {
                        self.turn_off(
                            SharedString::from(format!("crash-duplicate-{index}-{n}")),
                            self.find_file(file),
                            file.clone().into(),
                        )
                    })
                    .collect();
                (t::crash::duplicate(&name, &files.join(", ")).into(), buttons)
            },
            CrashCause::BrokenFile { file } => (
                t::crash::broken_file(file).into(),
                self.turn_off(first, self.find_file(file), file.clone().into()).into_iter().collect(),
            ),
            CrashCause::ModFailed(failed) => (
                t::crash::mod_failed(&self.name_of(failed)).into(),
                self.turn_off_mod(first, failed).into_iter().collect(),
            ),
            CrashCause::ModInvolved(involved) => {
                (self.name_of(involved), self.turn_off_mod(first, involved).into_iter().collect())
            },
            CrashCause::GraphicsDriver => (t::crash::graphics_driver().into(), Vec::new()),
        }
    }

    fn more_memory(&self, button: impl Into<ElementId>, memory_max: Option<u32>, cx: &App) -> PxButton {
        let entry = self.entry.read(cx);
        let Some(max) = memory_max else {
            // Without a limit Java picks one that fits the computer, so there's no number to raise.
            let name = entry.name.clone();
            return PxButton::new(button).label(t::crash::open_settings()).on_click(move |_, window, cx| {
                InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Settings;
                window.close_dialog(cx);
                crate::root::switch_page(
                    PageType::InstancePage { name: name.clone() },
                    &[PageType::Instances],
                    window,
                    cx,
                );
            });
        };
        let gb = max / 1024 + 2;
        let memory = InstanceMemoryConfiguration {
            enabled: true,
            max: gb * 1024,
            ..entry.configuration.memory.unwrap_or_default()
        };
        let done = entry
            .configuration
            .memory
            .is_some_and(|current| current.enabled && current.max >= memory.max);
        let (id, backend_handle) = (self.id, self.data.backend_handle.clone());
        PxButton::new(button)
            .label(t::crash::use_memory(gb))
            .disabled(done)
            .on_click(move |_, _, _| {
                backend_handle.send(MessageToBackend::SetInstanceMemory { id, memory });
            })
    }
}

pub fn open(id: InstanceID, report: CrashReport, data: DataEntities, window: &mut Window, cx: &mut App) {
    let Some(entry) = data.instances.read(cx).entries.get(&id).cloned() else {
        return;
    };
    if crate::modals::find_broken_mod::game_crashed(id, &data, window, cx) {
        return;
    }
    let title: SharedString = if report.finds_versions {
        version_fix::start(id, cx);
        t::crash::title_start(&entry.read(cx).name).into()
    } else {
        t::crash::title(&entry.read(cx).name).into()
    };
    let fix_state = cx.new(|_| version_fix::FixState::default());

    window.open_dialog(cx, move |dialog, window, cx| {
        let fixes = report.finds_versions.then(|| version_fix::section(id, &fix_state, window, cx)).flatten();
        let (instance, muted) = (entry.read(cx), cx.theme().muted_foreground);
        // Needed to know which files the mods are in.
        instance.content_states.observe(ContentFolder::Mods);
        let crashed = CrashedInstance {
            id,
            data: data.clone(),
            mods: instance.content[ContentFolder::Mods].read(cx).clone(),
            entry: entry.clone(),
        };

        let subtitle = match report.causes.first() {
            None => t::crash::unknown(),
            Some(CrashCause::ModInvolved(_)) => t::crash::subtitle_involved(),
            Some(_) => t::crash::subtitle_certain(),
        };
        let causes = report.causes.iter().enumerate().map(|(index, cause)| {
            if fixes.is_some()
                && let Some(conflict) = version_fix::conflict(cause, |crash_mod| crashed.name_of(crash_mod), cx)
            {
                return conflict;
            }
            let (text, buttons) = crashed.explain(index, cause, &report, cx);
            v_flex()
                .gap_2()
                .child(text)
                .when(!buttons.is_empty(), |this| this.child(h_flex().flex_wrap().gap_2().children(buttons)))
        });

        let causes: Vec<_> = causes.collect();
        let is_conflict = fixes.is_some();

        let (name, data) = (instance.name.clone(), data.clone());
        let fix_button = version_fix::button(id, name.clone(), &fix_state, &data, cx).filter(|_| is_conflict);
        dialog.pixel_title(title.clone(), cx).width(px(520.0)).line_height(rems(1.25)).child(
            v_flex()
                .w_full()
                .gap_4()
                // A conflict is certain, and says it all.
                .when(!is_conflict, |this| this.child(div().text_color(muted).child(subtitle)))
                .children(causes)
                .children(fixes)
                .when_some(report.description.clone(), |this, description| {
                    this.child(div().text_sm().text_color(muted).child(SharedString::from(description)))
                })
                .children(report.weak_graphics.as_ref().map(|graphics| {
                    let tip = if cfg!(target_os = "windows") {
                        t::crash::weak_graphics_windows()
                    } else if cfg!(target_os = "linux") {
                        t::crash::weak_graphics_linux()
                    } else {
                        ""
                    };
                    div().child(format!("{} {tip}", t::crash::weak_graphics(&graphics.used, &graphics.better)))
                }))
                .children(crate::undo_update::crash_hint(id, &data, cx))
                // Turning off half of the mods at a time finds what the log doesn't tell.
                .when(matches!(report.causes.first(), None | Some(CrashCause::ModInvolved(_))), |this| {
                    let data = data.clone();
                    this.child(h_flex().child(PxButton::new("crash-find-mod").label(t::mod_search::title()).on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            crate::modals::find_broken_mod::open(id, data.clone(), window, cx);
                        },
                    )))
                })
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .when_some(report.file.clone(), |this, file| {
                            let backend_handle = data.backend_handle.clone();
                            // The text of the first button lines up with the text above.
                            this.ml(px(-12.0)).child(open_report(file.clone())).child(
                                PxButton::new("crash-upload").ghost().label(t::crash::upload()).on_click(
                                    move |_, window, cx| {
                                        crate::root::upload_log_file(file.clone(), &backend_handle, window, cx);
                                    },
                                ),
                            )
                        })
                        .child(div().flex_1())
                        .child(fix_button.unwrap_or_else(|| {
                            let button = PxButton::new("crash-play-again").label(t::crash::play_again());
                            // While Pandora is still looking for a fix, playing again doesn't help.
                            let button = if is_conflict { button } else { button.primary() };
                            button.on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                crate::root::start_instance(id, name.clone(), None, &data, window, cx);
                            })
                        })),
                ),
        )
    });
}

fn open_report(file: Arc<Path>) -> PxButton {
    let is_report = file.extension().is_some_and(|extension| extension == "txt");
    PxButton::new("crash-open-report")
        .ghost()
        .label(if is_report {
            t::crash::open_report()
        } else {
            t::crash::open_log()
        })
        .on_click(move |_, _, _| {
            if let Err(err) = open::that_detached(&*file) {
                log::error!("Unable to open {file:?}: {err}");
            }
        })
}
