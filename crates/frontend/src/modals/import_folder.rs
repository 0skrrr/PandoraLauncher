//! Asks for a Minecraft folder and makes an instance from it.

use bridge::{folder_import::FoundFolder, message::MessageToBackend, modal_action::ModalAction};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, WindowExt, h_flex,
    input::{Input, InputEvent, InputState},
    notification::NotificationType,
    v_flex,
};
use schema::loader::Loader;

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField, pixel_tabs::PxSegmented},
    entity::DataEntities,
    labelled,
    modals::world::format_size,
};

const LOADERS: [Loader; 4] = [Loader::Vanilla, Loader::Fabric, Loader::Forge, Loader::NeoForge];

struct ImportFolder {
    folder: FoundFolder,
    data: DataEntities,
    name: Entity<InputState>,
    version: Entity<InputState>,
}

pub fn pick(data: DataEntities, window: &mut Window, cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(t::import_folder::pick().into()),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let (channel, found) = tokio::sync::oneshot::channel();
            data.backend_handle.send(MessageToBackend::FindMinecraftFolder {
                path: path.into(),
                channel,
            });
            let found = found.await.ok().flatten();
            _ = cx.update(|window, cx| match found {
                Some(folder) => open(folder, data, window, cx),
                None => window.push_notification((NotificationType::Error, t::import_folder::nothing()), cx),
            });
        })
        .detach();
}

fn open(folder: FoundFolder, data: DataEntities, window: &mut Window, cx: &mut App) {
    let taken = instance_names(&data, cx);
    let mut name = folder.name.clone();
    let mut n = 2;
    while taken.iter().any(|taken| *taken == name) {
        name = format!("{} {n}", folder.name);
        n += 1;
    }
    let version = folder.configuration.minecraft_version;
    let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
    let version = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(version.as_str())
            .placeholder(t::import_folder::version_example())
    });
    let view = cx.new(|cx| {
        for input in [&name, &version] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify()).detach();
        }
        ImportFolder {
            folder,
            data,
            name,
            version,
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::import_folder::title(), cx)
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

fn instance_names(data: &DataEntities, cx: &App) -> Vec<SharedString> {
    data.instances
        .read(cx)
        .entries
        .values()
        .map(|instance| instance.read(cx).name.clone())
        .collect()
}

impl ImportFolder {
    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut folder = self.folder.clone();
        folder.name = self.name.read(cx).value().to_string();
        let version = self.version.read(cx).value();
        if folder.configuration.minecraft_version != version.trim() {
            folder.configuration.minecraft_version = version.trim().into();
            folder.configuration.preferred_loader_version = None;
        }
        let modal_action = ModalAction::default();
        self.data.backend_handle.send(MessageToBackend::ImportMinecraftFolder {
            folder,
            modal_action: modal_action.clone(),
        });
        window.close_dialog(cx);
        crate::modals::generic::show_modal(
            window,
            cx,
            t::import_folder::title().into(),
            t::import::error_importing().into(),
            modal_action,
        );
    }
}

impl Render for ImportFolder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let name = self.name.read(cx).value();
        let name_taken = instance_names(&self.data, cx).contains(&name);
        let name_ok = !name_taken && crate::is_valid_instance_name(&name);
        let version_ok = !self.version.read(cx).value().trim().is_empty();
        let FoundFolder {
            minecraft,
            mods,
            worlds,
            size,
            configuration,
            ..
        } = &self.folder;
        let view = cx.entity();

        v_flex()
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .text_color(muted)
                    .child(div().w_full().truncate().child(minecraft.to_string_lossy().into_owned()))
                    .child(t::import_folder::found(*mods, *worlds, &format_size(*size))),
            )
            .child(labelled(
                t::import_folder::name(),
                v_flex()
                    .gap_1()
                    .child(Input::new(&self.name).when(!name_ok, |this| this.border_color(danger)).pixel_field(cx))
                    .when(name_taken, |this| {
                        this.child(div().text_color(danger).child(t::import_folder::name_taken()))
                    }),
            ))
            .child(labelled(
                t::import_folder::version(),
                v_flex()
                    .gap_1()
                    .child(Input::new(&self.version).pixel_field(cx))
                    .when(self.folder.configuration.minecraft_version.is_empty(), |this| {
                        this.child(div().text_color(muted).child(t::import_folder::version_unknown()))
                    }),
            ))
            .child(labelled(
                t::import_folder::loader(),
                h_flex().child(
                    LOADERS
                        .iter()
                        .fold(PxSegmented::new("import-loader"), |control, loader| {
                            control.item(loader.pretty_name(), None)
                        })
                        .selected(LOADERS.iter().position(|loader| *loader == configuration.loader).unwrap_or(0))
                        .on_select(move |index, _, cx| {
                            view.update(cx, |view, cx| {
                                view.folder.configuration.loader = LOADERS[index];
                                view.folder.configuration.preferred_loader_version = None;
                                cx.notify();
                            })
                        }),
                ),
            ))
            .child(div().text_color(muted).child(t::import_folder::copies()))
            .child(
                h_flex().justify_end().child(
                    PxButton::new("import-folder")
                        .primary()
                        .label(t::import::label())
                        .disabled(!name_ok || !version_ok)
                        .on_click(cx.listener(|view, _, window, cx| view.import(window, cx))),
                ),
            )
    }
}
