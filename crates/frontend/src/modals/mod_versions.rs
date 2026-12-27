//! The versions of a mod that an instance has. One of them is used on this computer: it's chosen in
//! the menu in the mod list, or in the Change version window, where versions are also added and removed.

use std::rc::Rc;

use bridge::{
    handle::BackendHandle,
    instance::{InstanceContentSummary, InstanceID},
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Icon, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};

use crate::{icon::PandoraIcon, interface_config::InterfaceConfig};

/// All versions of `summary` in `content`, newest first.
pub fn all(content: &[InstanceContentSummary], summary: &InstanceContentSummary) -> Vec<InstanceContentSummary> {
    let mut versions: Vec<_> = content.iter().filter(|other| other.is_same_mod(summary)).cloned().collect();
    versions.sort_by(|a, b| {
        lexical_sort::natural_lexical_cmp(&b.content_summary.version_str, &a.content_summary.version_str)
            .then_with(|| a.filename_when_on().cmp(b.filename_when_on()))
    });
    versions
}

/// The version, or the name of the file if that's the only thing to tell two of them apart.
pub fn name(version: &InstanceContentSummary, versions: &[InstanceContentSummary]) -> SharedString {
    let is_unique = versions
        .iter()
        .filter(|other| other.content_summary.version_str == version.content_summary.version_str)
        .count()
        < 2;
    if is_unique && !version.content_summary.version_str.is_empty() {
        version.content_summary.version_str.clone().into()
    } else {
        version.filename_when_on().to_string().into()
    }
}

/// The version of a mod in the mod list, as a menu to use another one.
pub fn menu(
    id: InstanceID,
    versions: Rc<[InstanceContentSummary]>,
    backend_handle: BackendHandle,
    secondary: Hsla,
    manage: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let used = versions.iter().find(|version| !version.other_version).unwrap_or(&versions[0]);
    let manage = Rc::new(manage);
    h_flex()
        .min_w_0()
        // The text lines up with the versions of the other mods, and the row is as high as theirs.
        .ml(px(-4.0))
        .h(px(19.0))
        .child(
            Button::new(("mod-version", used.filename_hash))
                .ghost()
                .xsmall()
                .compact()
                .max_w_full()
                .child(div().min_w_0().truncate().text_base().text_color(secondary).child(name(used, &versions)))
                .dropdown_caret(true)
                .tooltip(t::mod_versions::menu_tooltip())
                .dropdown_menu(move |mut menu, _, _| {
                    for version in versions.iter() {
                        let (backend_handle, content_id) = (backend_handle.clone(), version.id);
                        menu = menu.item(
                            PopupMenuItem::new(name(version, &versions)).checked(!version.other_version).on_click(
                                move |_, _, _| backend_handle.send(MessageToBackend::UseModVersion { id, content_id }),
                            ),
                        );
                    }
                    let manage = manage.clone();
                    menu.separator().item(
                        PopupMenuItem::new(t::mod_versions::manage()).on_click(move |_, window, cx| manage(window, cx)),
                    )
                }),
        )
        .into_any_element()
}

/// The list of versions in the Change version window.
pub fn list(id: InstanceID, versions: &[InstanceContentSummary], backend_handle: &BackendHandle, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let hover = theme.list_hover;
    let rows = versions.iter().enumerate().map(|(index, version)| {
        let content_id = version.id;
        let is_used = !version.other_version;
        let (row_handle, remove_handle) = (backend_handle.clone(), backend_handle.clone());
        let use_handle = backend_handle.clone();
        h_flex()
            .id(("version", index))
            .h(px(40.0))
            .pl_2()
            .pr_1()
            .gap_2()
            .when(index > 0, |this| this.border_t_1().border_color(theme.border))
            .child(
                div()
                    .size(px(24.0))
                    .flex_none()
                    .when(is_used, |this| this.child(Icon::new(PandoraIcon::Check).size(px(24.0)))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .line_height(rems(1.1))
                    .child(div().truncate().child(name(version, versions)))
                    .child(div().truncate().text_xs().text_color(muted).child(version.filename_when_on().to_string())),
            )
            .map(|this| {
                if is_used {
                    return this.child(div().pr_2().text_sm().text_color(muted).child(if version.enabled {
                        t::mod_versions::in_use()
                    } else {
                        t::mod_versions::selected()
                    }));
                }
                this.cursor_pointer()
                    .hover(|style| style.bg(hover))
                    .on_click(move |_, _, _| row_handle.send(MessageToBackend::UseModVersion { id, content_id }))
                    .child(Button::new(("use-version", index)).ghost().label(t::mod_versions::use_this()).on_click(
                        move |_, _, cx| {
                            cx.stop_propagation();
                            use_handle.send(MessageToBackend::UseModVersion { id, content_id });
                        },
                    ))
                    .child(
                        Button::new(("remove-version", index))
                            .ghost()
                            .icon(PandoraIcon::Trash2)
                            .tooltip(t::mod_versions::remove())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                remove_handle.send(MessageToBackend::DeleteContent {
                                    id,
                                    content_ids: vec![content_id],
                                });
                            }),
                    )
            })
    });
    v_flex()
        .gap_1()
        .child(div().text_sm().text_color(muted).child(t::mod_versions::downloaded()))
        .child(
            v_flex()
                .id("versions")
                .max_h(px(200.0))
                .overflow_y_scroll()
                .border_1()
                .border_color(theme.border)
                .rounded(theme.radius)
                .children(rows),
        )
        .when(InterfaceConfig::get(cx).instance_backup_folder.is_some(), |this| {
            this.child(div().text_xs().text_color(muted).child(t::mod_versions::per_computer()))
        })
}
