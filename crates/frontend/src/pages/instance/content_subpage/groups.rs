//! Groups of mods: a dropdown above the mod list that shows all mods, all mods under the name of their
//! group, or one group, which it turns on or off with one switch. Mods are put in a group by selecting them in the list.

use std::{collections::BTreeSet, rc::Rc};

use bridge::{
    instance::{InstanceContentSummary, InstanceID},
    message::MessageToBackend,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    v_flex,
};
use rustc_hash::FxHashMap;
use schema::mod_groups::{ModGroup, mod_key, move_mods, rename};

use super::{ContentType, InstanceContentSubpage};
use crate::{
    component::{
        content_list::GroupSwitch,
        pixel::display_font,
        pixel_button::{PixelButton as _, PxButton, PxButtonKind},
        pixel_dialog::PixelDialog,
        pixel_field::PixelField,
    },
    icon::PandoraIcon,
    interface_config::InterfaceConfig,
};

#[derive(Default)]
struct ModGroups(FxHashMap<InstanceID, Vec<ModGroup>>);

impl Global for ModGroups {}

pub fn set_groups(id: InstanceID, groups: Vec<ModGroup>, cx: &mut App) {
    cx.default_global::<ModGroups>().0.insert(id, groups);
}

pub fn key(summary: &InstanceContentSummary) -> String {
    mod_key(summary.content_summary.id.as_deref(), &summary.filename)
}

impl InstanceContentSubpage {
    /// Loads the groups, which can have been changed on another computer.
    pub(super) fn init_groups(&self, cx: &mut Context<Self>) {
        if !matches!(self.content_type, ContentType::Mods) {
            return;
        }
        self.backend_handle.send(MessageToBackend::LoadModGroups { id: self.instance });
        cx.observe_global::<ModGroups>(|page, cx| page.show_group(page.group.clone(), cx))
            .detach();
        // The row changes with the selection.
        cx.observe(&self.content_list, |_, _, cx| cx.notify()).detach();
    }

    fn groups(&self, cx: &App) -> Vec<ModGroup> {
        cx.try_global::<ModGroups>()
            .and_then(|groups| groups.0.get(&self.instance))
            .cloned()
            .unwrap_or_default()
    }

    fn change_groups(&mut self, change: impl FnOnce(&mut Vec<ModGroup>), cx: &mut Context<Self>) {
        let mut groups = self.groups(cx);
        change(&mut groups);
        self.backend_handle.send(MessageToBackend::SetModGroups {
            id: self.instance,
            groups: groups.clone(),
        });
        set_groups(self.instance, groups, cx);
    }

    /// Shows only the mods of this group, or all mods if there is no such group.
    fn show_group(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let groups = self.groups(cx);
        let group = name.and_then(|name| groups.iter().find(|group| group.name == name).cloned());
        let by_group = group.is_none() && !groups.is_empty() && InterfaceConfig::get(cx).instance_mods_by_group;
        self.group = group.as_ref().map(|group| group.name.clone());
        let content = self.content.read(cx).clone();
        self.content_list.update(cx, |list, cx| {
            let delegate = list.delegate_mut();
            delegate.show_groups(group.map(|group| group.mods), if by_group { groups } else { Vec::new() });
            delegate.clear_selection();
            if let Some(content) = &content {
                delegate.set_content(content);
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn render_groups(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !matches!(self.content_type, ContentType::Mods) {
            return None;
        }
        let groups = self.groups(cx);
        let selected: BTreeSet<String> = self.content_list.read(cx).delegate().selected_content().map(key).collect();
        if groups.is_empty() && selected.is_empty() {
            return None;
        }

        let content = self.content.read(cx).clone();
        let mods: Vec<(String, &InstanceContentSummary)> = content
            .iter()
            .flat_map(|content| content.iter())
            .filter(|summary| !summary.other_version)
            .map(|summary| (key(summary), summary))
            .collect();
        let in_group = |group: &ModGroup| {
            mods.iter()
                .filter(|(key, _)| group.mods.contains(key))
                .map(|(_, summary)| *summary)
                .collect::<Vec<_>>()
        };

        let shown = groups.iter().position(|group| Some(&group.name) == self.group.as_ref());
        let by_group = InterfaceConfig::get(cx).instance_mods_by_group;
        // The name, the number of mods, and what to show: a group, or all mods with or without the group names.
        let mut choices: Vec<(SharedString, Option<usize>, Option<String>, bool)> = vec![
            (t::mod_groups::all().into(), Some(mods.len()), None, false),
            (t::mod_groups::by_group().into(), None, None, true),
        ];
        choices.extend(groups.iter().map(|group| {
            let count = in_group(group).len();
            (group.name.clone().into(), Some(count), Some(group.name.clone()), by_group)
        }));
        let current = shown.map_or(by_group as usize, |index| index + 2);
        let page = cx.entity();
        let show = Button::new("mod-groups")
            .label(t::mod_groups::show(&choices[current].0))
            .dropdown_caret(true)
            .pixel(PxButtonKind::Secondary)
            .dropdown_menu(move |mut menu, _, _| {
                for (index, (name, count, group, by_group)) in choices.iter().cloned().enumerate() {
                    if index == 2 {
                        menu = menu.separator();
                    }
                    let page = page.clone();
                    let item = PopupMenuItem::element(move |_, cx| {
                        h_flex()
                            // Shortens long names, and stays clear of the scrollbar.
                            .w(px(240.0))
                            .gap_4()
                            .justify_between()
                            .child(div().min_w_0().truncate().child(name.clone()))
                            .children(count.map(|count| {
                                div().flex_none().text_color(cx.theme().muted_foreground).child(count.to_string())
                            }))
                    });
                    menu = menu.item(item.checked(index == current).on_click(move |_, _, cx| {
                        InterfaceConfig::get_mut(cx).instance_mods_by_group = by_group;
                        page.update(cx, |page, cx| page.show_group(group.clone(), cx));
                    }));
                }
                menu.min_w(px(292.0)).scrollable(true)
            });

        let actions = if !selected.is_empty() {
            Some(self.group_selected_button(&groups, selected, cx))
        } else if let Some(index) = shown {
            Some(self.group_actions(&groups[index], in_group(&groups[index]), cx))
        } else {
            self.open_all_button(cx)
        };

        Some(
            h_flex()
                .gap_2()
                .mb_3()
                .when(!groups.is_empty(), |this| this.child(show))
                .child(div().flex_1())
                .children(actions)
                .into_any_element(),
        )
    }

    /// Closes all groups, so that only their names show, or opens them again.
    fn open_all_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let any_open = self.content_list.read(cx).delegate().any_group_open(cx)?;
        let list = self.content_list.clone();
        Some(
            Button::new("open-groups")
                .ghost()
                .label(if any_open {
                    t::mod_groups::close_all()
                } else {
                    t::mod_groups::open_all()
                })
                .font_family(display_font(cx))
                .font_weight(FontWeight::MEDIUM)
                .on_click(move |_, _, cx| {
                    list.update(cx, |list, cx| {
                        list.delegate_mut().set_all_groups_open(!any_open, cx);
                        cx.notify();
                    });
                })
                .into_any_element(),
        )
    }

    /// Puts the selected mods in a group.
    fn group_selected_button(
        &self,
        groups: &[ModGroup],
        selected: BTreeSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let page = cx.entity();
        let is_grouped = groups.iter().any(|group| !group.mods.is_disjoint(&selected));
        let names: Vec<String> = groups
            .iter()
            .filter(|group| !selected.is_subset(&group.mods))
            .map(|group| group.name.clone())
            .collect();
        Button::new("group-selected")
            .ghost()
            .icon(PandoraIcon::Folder)
            .label(t::mod_groups::add_to_group(selected.len()))
            .font_family(display_font(cx))
            .font_weight(FontWeight::MEDIUM)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu.scrollable(true);
                let move_to = |to: Option<String>| {
                    let (page, selected) = (page.clone(), selected.clone());
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        page.update(cx, |page, cx| {
                            page.change_groups(|groups| move_mods(groups, selected.clone(), to.as_deref()), cx)
                        });
                    }
                };
                for name in &names {
                    menu = menu.item(PopupMenuItem::new(name.clone()).on_click(move_to(Some(name.clone()))));
                }
                if !names.is_empty() {
                    menu = menu.separator();
                }
                let (page, selected) = (page.clone(), selected.clone());
                menu.item(PopupMenuItem::new(t::mod_groups::new_group()).on_click(move |_, window, cx| {
                    let (page, selected) = (page.clone(), selected.clone());
                    ask_name(
                        t::mod_groups::new_group(),
                        "",
                        move |name, cx| {
                            page.update(cx, |page, cx| {
                                page.change_groups(|groups| move_mods(groups, selected.clone(), Some(name)), cx)
                            });
                        },
                        window,
                        cx,
                    );
                }))
                .when(is_grouped, |menu| {
                    menu.item(PopupMenuItem::new(t::mod_groups::take_out()).on_click(move_to(None)))
                })
            })
            .into_any_element()
    }

    /// The switch and the menu of the group that is shown.
    fn group_actions(
        &self,
        group: &ModGroup,
        mods: Vec<&InstanceContentSummary>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = GroupSwitch::new(mods.into_iter());

        let (page, name) = (cx.entity(), group.name.clone());
        let menu = Button::new("group-more").ghost().icon(PandoraIcon::Ellipsis).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, _, _| {
                let (rename_page, rename_from) = (page.clone(), name.clone());
                let (delete_page, delete_name) = (page.clone(), name.clone());
                menu.item(PopupMenuItem::new(t::mod_groups::rename()).on_click(move |_, window, cx| {
                    let (page, from) = (rename_page.clone(), rename_from.clone());
                    ask_name(
                        t::mod_groups::rename(),
                        &rename_from,
                        move |name, cx| {
                            page.update(cx, |page, cx| {
                                page.group = Some(name.to_string());
                                let closed = &mut InterfaceConfig::get_mut(cx).instance_mod_groups_closed;
                                if closed.contains(&from) {
                                    closed.insert(name.to_string());
                                }
                                page.change_groups(|groups| rename(groups, &from, name), cx);
                            });
                        },
                        window,
                        cx,
                    );
                }))
                .item(PopupMenuItem::new(t::mod_groups::ungroup()).on_click(move |_, _, cx| {
                    delete_page.update(cx, |page, cx| {
                        page.change_groups(|groups| groups.retain(|group| group.name != delete_name), cx)
                    });
                }))
            },
        );

        h_flex()
            .gap_2()
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(t::mod_groups::on_count(switch.on, switch.content_ids.len())),
            )
            .child(switch.toggle("group-toggle", self.instance, self.backend_handle.clone()))
            .child(menu)
            .into_any_element()
    }
}

/// Asks for the name of a group.
fn ask_name(
    title: &'static str,
    current: &str,
    save: impl Fn(&str, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(current.to_string())
            .placeholder(t::mod_groups::name())
    });
    let save = Rc::new(move |input: &Entity<InputState>, window: &mut Window, cx: &mut App| {
        let name = input.read(cx).value().trim().to_string();
        if !name.is_empty() {
            window.close_dialog(cx);
            save(&name, cx);
        }
    });
    window
        .subscribe(&input, cx, {
            let save = save.clone();
            move |input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    save(&input, window, cx);
                }
            }
        })
        .detach();
    let focus = input.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (field, save, input) = (Input::new(&input).pixel_field(cx), save.clone(), input.clone());
        dialog.pixel_title(title, cx).child(
            v_flex().w_full().gap_4().child(field).child(
                h_flex().w_full().justify_end().child(
                    PxButton::new("save-group")
                        .primary()
                        .label(t::mod_groups::save())
                        .on_click(move |_, window, cx| save(&input, window, cx)),
                ),
            ),
        )
    });
    // Opening the dialog moves the focus to it, so this comes after.
    focus.update(cx, |input, cx| input.focus(window, cx));
}
