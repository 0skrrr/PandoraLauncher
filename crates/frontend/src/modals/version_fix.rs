//! The ways to solve a conflict between mods in the crash window, mostly with other versions of them.
//! The backend finds them, see `version_fix.rs` there.

use bridge::{
    crash::CrashCause,
    instance::InstanceID,
    message::MessageToBackend,
    modal_action::ModalAction,
    version_fix::{VersionChange, VersionFix, VersionFixes, short_version},
};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, Icon, Sizable, WindowExt, h_flex, spinner::Spinner, v_flex};
use rustc_hash::FxHashMap;

use crate::{
    component::{pixel::keyboard_focus, pixel_button::PxButton},
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
};

/// `None` while the backend is looking.
#[derive(Default)]
struct Found(FxHashMap<InstanceID, Option<VersionFixes>>);

impl Global for Found {}

pub fn start(id: InstanceID, cx: &mut App) {
    cx.default_global::<Found>().0.insert(id, None);
}

pub fn set_found(id: InstanceID, fixes: VersionFixes, cx: &mut App) {
    cx.default_global::<Found>().0.insert(id, Some(fixes));
    cx.refresh_windows();
}

/// What the user does in the window.
#[derive(Default)]
pub struct FixState {
    selected: usize,
    fixing: bool,
}

/// What doesn't work together, if the cause is a conflict between mods.
pub fn conflict(cause: &CrashCause, name: impl Fn(&bridge::crash::CrashMod) -> SharedString, cx: &App) -> Option<Div> {
    let (text, detail) = match cause {
        CrashCause::Incompatible {
            a,
            b,
            a_version,
            b_version,
            range,
        } => {
            let with_version = |name: &str, version: &str| format!("{name} {version}").trim_end().to_string();
            let (a, b) = (name(a), name(b));
            let text = t::crash::incompatible(&with_version(&a, a_version), &with_version(&b, b_version));
            let detail = (&**range != "any version").then(|| t::crash::incompatible_range(&a, range, &b));
            (text, detail)
        },
        CrashCause::WrongVersion { by, needs, range, has } => {
            (t::crash::wrong_version(&name(by), range, &name(needs), short_version(has)), None)
        },
        _ => return None,
    };
    let muted = cx.theme().muted_foreground;
    Some(
        v_flex()
            .gap_1()
            .child(div().font_weight(FontWeight::MEDIUM).child(text))
            .children(detail.map(|detail| div().text_sm().text_color(muted).child(detail))),
    )
}

/// The list of fixes, or `None` if none was found.
pub fn section(id: InstanceID, state: &Entity<FixState>, window: &mut Window, cx: &mut App) -> Option<Div> {
    let (muted, warning) = (cx.theme().muted_foreground, cx.theme().warning);
    let Some(found) = cx.try_global::<Found>()?.0.get(&id)?.clone() else {
        return Some(
            v_flex().child(
                h_flex()
                    .gap_2()
                    .text_color(muted)
                    .child(Spinner::new().color(muted).with_size(px(16.0)))
                    .child(t::version_fix::looking()),
            ),
        );
    };
    let hint = |text: &'static str| div().text_sm().child(text);
    let incomplete = found.incomplete.then(|| hint(t::version_fix::incomplete()).text_color(warning));
    if found.fixes.is_empty() {
        return incomplete.map(|incomplete| v_flex().child(incomplete));
    }

    let has_versions = found.fixes.iter().any(|fix| fix.changes.iter().any(|change| change.to.is_some()));
    let is_synced = InterfaceConfig::get(cx).instance_backup_folder.is_some();
    let (border, radius) = (cx.theme().border, cx.theme().radius);
    let rows: Vec<_> = found
        .fixes
        .iter()
        .enumerate()
        .map(|(index, fix)| row(index, fix, state, window, cx))
        .collect();
    Some(
        v_flex()
            .gap_2()
            .child(hint(t::version_fix::choose()).text_color(muted))
            .child(
                v_flex()
                    .id("version-fixes")
                    .max_h(px(320.0))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded(radius)
                    .children(rows),
            )
            .child(match (has_versions, is_synced) {
                (true, true) => hint(t::version_fix::old_stay())
                    .text_color(muted)
                    .child(div().child(t::version_fix::per_computer())),
                (true, false) => hint(t::version_fix::old_stay()).text_color(muted),
                (false, _) => hint(t::version_fix::no_version())
                    .text_color(muted)
                    .when(found.incomplete, |this| this.hidden()),
            })
            .children(incomplete),
    )
}

fn row(index: usize, fix: &VersionFix, state: &Entity<FixState>, window: &mut Window, cx: &mut App) -> AnyElement {
    let (is_selected, fixing) = {
        let state = state.read(cx);
        (state.selected == index, state.fixing)
    };
    let theme = cx.theme();
    let (muted, border, hover, active) =
        (theme.muted_foreground, theme.border, theme.list_hover, theme.list_active.opacity(0.5));
    let (main, others) = fix.changes.split_first().expect("a fix changes something");
    let title = match &main.to {
        Some(new) => t::version_fix::use_version(&main.name, &new.version),
        None => t::crash::turn_off(&main.name),
    };
    let show_others = is_selected && !others.is_empty();
    let detail = match (&main.to, show_others) {
        (Some(_), true) => Some(t::version_fix::with_others(&main.from)),
        (None, true) => Some(t::version_fix::off_with_others().to_string()),
        (Some(_), false) if others.is_empty() => Some(t::version_fix::instead_of(&main.from)),
        (None, false) if others.is_empty() => None,
        _ => {
            let names = |are_off: bool| {
                let others = others.iter().filter(|change| change.to.is_none() == are_off);
                others.map(|change| &*change.name).collect::<Vec<_>>().join(", ")
            };
            let (changed, off) = (names(false), names(true));
            let changed = (!changed.is_empty()).then(|| t::version_fix::also_changes(&changed));
            let off = (!off.is_empty()).then(|| t::version_fix::also_turns_off(&off));
            Some(changed.into_iter().chain(off).collect::<Vec<_>>().join(" "))
        },
    };
    let other = |change: &VersionChange| {
        let text: SharedString = match &change.to {
            Some(new) => t::version_fix::change(&change.from, &new.version).into(),
            None => t::version_fix::off().into(),
        };
        h_flex()
            .w_full()
            .gap_3()
            .justify_between()
            .child(div().min_w_0().truncate().child(SharedString::from(change.name.clone())))
            .child(div().flex_none().text_color(muted).child(text))
    };

    let click = state.clone();
    let content = h_flex()
        .id(("version-fix", index))
        .items_start()
        .w_full()
        .py_2()
        .pl_2()
        .pr_3()
        .gap_2()
        .when(index > 0, |this| this.border_t_1().border_color(border))
        .when(is_selected, |this| this.bg(active))
        .when(!is_selected && !fixing, |this| this.cursor_pointer().hover(|style| style.bg(hover)))
        .child(
            div()
                .size(px(24.0))
                .flex_none()
                .when(is_selected, |this| this.child(Icon::new(PandoraIcon::Check).size(px(24.0)))),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().py(px(2.0)).child(title))
                .children(detail.map(|detail| div().text_sm().text_color(muted).child(detail)))
                .when(show_others, |this| {
                    this.child(v_flex().pt_1().gap_1().text_sm().children(others.iter().map(other)))
                }),
        )
        .on_click(move |_, _, cx| {
            click.update(cx, |state, cx| {
                if !state.fixing {
                    state.selected = index;
                    cx.notify();
                }
            });
            cx.refresh_windows();
        });
    keyboard_focus(content, ("version-fix-focus", index).into(), window, cx).into_any_element()
}

/// The main button of the window while there are fixes: does the selected one and starts the game.
pub fn button(
    id: InstanceID,
    name: SharedString,
    state: &Entity<FixState>,
    data: &DataEntities,
    cx: &App,
) -> Option<PxButton> {
    let found = cx.try_global::<Found>()?.0.get(&id)?.as_ref()?;
    let FixState { selected, fixing } = *state.read(cx);
    let fix = found.fixes.get(selected).or(found.fixes.first())?.clone();
    let button = PxButton::new("crash-fix-and-play").primary();
    if fixing {
        return Some(button.label(t::version_fix::fixing()).disabled(true));
    }
    let (state, data) = (state.downgrade(), data.clone());
    Some(button.label(t::version_fix::fix_and_play()).on_click(move |_, window, cx| {
        _ = state.update(cx, |state, _| state.fixing = true);
        let modal_action = ModalAction::default();
        let (done, is_done) = tokio::sync::oneshot::channel();
        modal_action.add_finish_effect(move || _ = done.send(()));
        data.backend_handle.send(MessageToBackend::UseVersionFix {
            id,
            fix: fix.clone(),
            modal_action: modal_action.clone(),
        });
        let error = t::version_fix::error().into();
        crate::modals::generic::show_notification(window, cx, error, modal_action.clone());

        let (state, data, name) = (state.clone(), data.clone(), name.clone());
        window
            .spawn(cx, async move |cx| {
                _ = is_done.await;
                _ = cx.update(|window, cx| {
                    // It's gone if the window was closed in the meantime.
                    let is_open = state.update(cx, |state, _| state.fixing = false).is_ok();
                    if is_open && modal_action.get_error_message().is_none() {
                        window.close_dialog(cx);
                        crate::root::start_instance(id, name, None, &data, window, cx);
                    }
                    window.refresh();
                });
            })
            .detach();
    }))
}
