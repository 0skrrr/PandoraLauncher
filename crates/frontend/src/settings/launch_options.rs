//! Launch settings for every instance on this computer: the sandbox, the wrapper command and, on
//! Linux, MangoHud, GameMode and graphics.

use std::rc::Rc;

use gpui::*;
use gpui_component::input::{Input, InputEvent, InputState};
use schema::backend_config::LaunchOptions;

use crate::{
    component::{pixel_field::PixelField, pixel_toggle::PxToggle},
    settings::{SettingGroup, SettingItem, SettingItemWidget},
};

type Text = fn() -> &'static str;

pub(super) fn group() -> SettingGroup {
    let sandbox_available = !cfg!(target_os = "linux")
        || (command::is_command_available("bwrap") && command::is_command_available("xdg-dbus-proxy"));

    #[allow(unused_mut)]
    let mut items = vec![
        toggle(
            "all-sandbox",
            t::settings::java::every::sandbox,
            if sandbox_available {
                t::settings::java::every::sandbox_desc
            } else {
                t::instance::security::sandbox::not_available
            },
            sandbox_available,
            |options| options.sandbox,
            |options, on| options.sandbox = on,
        ),
        toggle(
            "all-wrapper",
            t::settings::java::every::wrapper,
            t::settings::java::every::wrapper_desc,
            true,
            |options| options.wrapper_command.as_ref().is_some_and(|wrapper| wrapper.enabled),
            |options, on| options.wrapper_command.get_or_insert_default().enabled = on,
        ),
        SettingItem {
            title: t::settings::java::every::command,
            description: t::settings::java::every::command_desc,
            widget: command_field(),
            ..Default::default()
        },
    ];

    #[cfg(target_os = "linux")]
    items.extend([
        toggle(
            "all-mangohud",
            t::instance::linux::use_mangohud,
            t::settings::java::every::linux_desc,
            command::is_command_available("mangohud"),
            |options| options.linux_wrapper.unwrap_or_default().use_mangohud,
            |options, on| options.linux_wrapper.get_or_insert_default().use_mangohud = on,
        ),
        toggle(
            "all-gamemode",
            t::instance::linux::use_gamemode,
            t::settings::java::every::linux_desc,
            command::is_command_available("gamemoderun"),
            |options| options.linux_wrapper.unwrap_or_default().use_gamemode,
            |options, on| options.linux_wrapper.get_or_insert_default().use_gamemode = on,
        ),
        toggle(
            "all-discrete-gpu",
            t::instance::linux::use_discrete_gpu,
            t::settings::java::every::linux_desc,
            true,
            |options| options.linux_wrapper.unwrap_or_default().use_discrete_gpu,
            |options, on| options.linux_wrapper.get_or_insert_default().use_discrete_gpu = on,
        ),
        toggle(
            "all-gl-threads",
            t::instance::linux::disable_gl_threaded_optimizations,
            t::settings::java::every::linux_desc,
            true,
            |options| options.linux_wrapper.unwrap_or_default().disable_gl_threaded_optimizations,
            |options, on| options.linux_wrapper.get_or_insert_default().disable_gl_threaded_optimizations = on,
        ),
    ]);

    SettingGroup {
        title: Some(t::settings::java::every),
        items: items.into(),
        searched_items: None,
    }
}

fn toggle(
    id: &'static str,
    title: Text,
    description: Text,
    available: bool,
    get: fn(&LaunchOptions) -> bool,
    set: fn(&mut LaunchOptions, bool),
) -> SettingItem {
    SettingItem {
        title,
        description,
        widget: SettingItemWidget::Backend(Rc::new(move |backend, _, cx| {
            let on = get(&backend.launch_options);
            // What is on can always be turned off.
            PxToggle::new(id)
                .checked(on)
                .disabled(!available && !on)
                .on_click(cx.listener(move |root, on, _, cx| root.set_launch_options(|options| set(options, *on), cx)))
                .into_any_element()
        })),
        ..Default::default()
    }
}

fn command_field() -> SettingItemWidget {
    SettingItemWidget::Backend(Rc::new(|backend, window, cx| {
        let wrapper = backend.launch_options.wrapper_command.clone().unwrap_or_default();
        let mut created = false;
        let state = window.use_keyed_state("all-wrapper-command", cx, |window, cx| {
            created = true;
            InputState::new(window, cx).default_value(wrapper.flags.to_string())
        });
        if created {
            cx.subscribe(&state, |root, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = state.read(cx).value();
                    root.set_launch_options(
                        |options| options.wrapper_command.get_or_insert_default().flags = value.as_str().into(),
                        cx,
                    );
                }
            })
            .detach();
        }
        Input::new(&state).w(px(280.0)).disabled(!wrapper.enabled).pixel_field(cx)
    }))
}
