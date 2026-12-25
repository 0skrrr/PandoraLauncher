//! What a right-click or the ••• of an instance offers, and the order and pins that the user gave
//! their instances.

use std::{rc::Rc, sync::Arc};

use bridge::{
    instance::{InstanceID, InstanceStatus},
    message::MessageToBackend,
};
use gpui::{prelude::*, *};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

use crate::{
    component::reorderable::SimpleDragPreview,
    entity::{DataEntities, instance::InstanceEntry},
    interface_config::InterfaceConfig,
    modals,
    pages::instance::instance_page::InstanceSubpageType,
    root,
    ui::PageType,
};

pub fn build(menu: PopupMenu, instance: &InstanceEntry, data: &DataEntities, cx: &App) -> PopupMenu {
    let id = instance.id;
    let name = instance.name.clone();
    let backend = data.backend_handle.clone();
    let instances = data.instances.clone();

    let start = match instance.status {
        InstanceStatus::NotRunning => PopupMenuItem::new(t::shell::play()).on_click({
            let (name, data) = (name.clone(), data.clone());
            move |_, window, cx| root::start_instance(id, name.clone(), None, &data, window, cx)
        }),
        InstanceStatus::Launching => PopupMenuItem::new(t::instance::start::starting()).disabled(true),
        InstanceStatus::Running | InstanceStatus::Stopping => PopupMenuItem::new(t::shell::stop()).on_click({
            let backend = backend.clone();
            move |_, _, _| backend.send(MessageToBackend::KillInstance { id })
        }),
    };
    let pinned = is_pinned(&name, cx);
    let default = instance.configuration.default_for_new;

    menu.item(start)
        .item(PopupMenuItem::new(t::shell::settings()).on_click({
            let name = name.clone();
            move |_, window, cx| {
                InterfaceConfig::get_mut(cx).instance_subpage = InstanceSubpageType::Settings;
                root::switch_page(PageType::InstancePage { name: name.clone() }, &[PageType::Instances], window, cx);
            }
        }))
        .item(PopupMenuItem::new(t::instance::open_folder()).on_click({
            let folder = instance.dot_minecraft_folder.clone();
            move |_, window, cx| crate::open_folder(&folder, window, cx)
        }))
        .separator()
        .item(
            PopupMenuItem::new(if pinned {
                t::instance_menu::unpin()
            } else {
                t::instance_menu::pin()
            })
            .on_click({
                let name = name.clone();
                move |_, _, cx| {
                    let pins = &mut InterfaceConfig::get_mut(cx).pinned_instances;
                    if pinned {
                        pins.retain(|pin| **pin != *name);
                    } else {
                        pins.push(name.as_str().into());
                    }
                    cx.refresh_windows();
                }
            }),
        )
        .item(
            PopupMenuItem::new(if default {
                t::instance_menu::not_default()
            } else {
                t::instance_menu::default()
            })
            .on_click({
                let backend = backend.clone();
                move |_, _, _| backend.send(MessageToBackend::SetDefaultInstance { id, value: !default })
            }),
        )
        .item(PopupMenuItem::new(t::instance_menu::move_to_group()).on_click({
            let (name, instances, backend) = (name.clone(), instances.clone(), backend.clone());
            move |_, window, cx| {
                modals::move_instance_to_group::open_move_instance_to_group_modal(
                    id,
                    name.clone(),
                    instances.clone(),
                    backend.clone(),
                    window,
                    cx,
                )
            }
        }))
        .item(PopupMenuItem::new(t::instance::duplicate::action()).on_click({
            let (name, backend) = (name.clone(), backend.clone());
            move |_, window, cx| {
                modals::duplicate_instance::open_duplicate_instance(
                    id,
                    name.clone(),
                    instances.clone(),
                    backend.clone(),
                    window,
                    cx,
                )
            }
        }))
        .item(PopupMenuItem::new(t::shared_pack::button()).on_click({
            let (name, backend) = (name.clone(), backend.clone());
            move |_, window, cx| modals::shared_pack::open(id, name.clone(), backend.clone(), window, cx)
        }))
        .separator()
        .item(PopupMenuItem::new(t::instance_menu::delete()).on_click(move |_, window, cx| {
            modals::delete_instance::open_delete_instance(id, name.clone(), backend.clone(), window, cx);
        }))
}

fn is_pinned(name: &str, cx: &App) -> bool {
    InterfaceConfig::get(cx).pinned_instances.iter().any(|pin| **pin == *name)
}

/// The pinned instances that exist, in the order in which they were pinned.
pub fn pinned(data: &DataEntities, cx: &App) -> Vec<InstanceEntry> {
    let entries = &data.instances.read(cx).entries;
    InterfaceConfig::get(cx)
        .pinned_instances
        .iter()
        .filter_map(|pin| entries.values().map(|entry| entry.read(cx)).find(|entry| *entry.name == **pin).cloned())
        .collect()
}

/// `items` in the user's order. Instances that aren't in it yet come first.
pub fn in_order<'a>(items: &'a [InstanceEntry], cx: &App) -> Vec<&'a InstanceEntry> {
    let order = &InterfaceConfig::get(cx).instance_order;
    let mut items: Vec<_> = items.iter().collect();
    items.sort_by_key(|item| order.iter().position(|name| **name == *item.name).map_or(0, |position| position + 1));
    items
}

/// Keeps an instance's place and pin when it gets a new name.
pub fn renamed(old: &str, new: &str, cx: &mut App) {
    let config = InterfaceConfig::get(cx);
    if !config.instance_order.iter().chain(&config.pinned_instances).any(|name| **name == *old) {
        return;
    }
    let config = InterfaceConfig::get_mut(cx);
    rename_in(&mut config.instance_order, old, new);
    rename_in(&mut config.pinned_instances, old, new);
}

fn rename_in(names: &mut Vec<Arc<str>>, old: &str, new: &str) {
    if !names.iter().any(|name| **name == *old) {
        return;
    }
    // A deleted instance could have had the new name.
    names.retain(|name| **name != *new);
    for name in names {
        if **name == *old {
            *name = new.into();
        }
    }
}

struct DraggedInstance {
    id: InstanceID,
    name: SharedString,
    group: Option<Arc<str>>,
}

/// The name of the dragged instance, next to the pointer instead of in the card's corner.
struct DragPreview {
    preview: Entity<SimpleDragPreview>,
    pointer: Point<Pixels>,
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().pl(self.pointer.x).pt(self.pointer.y).child(self.preview.clone())
    }
}

/// Lets the user drag a card onto another one to put it there, also into the other one's group.
/// `order` has the names of all cards as they are now.
pub fn reorderable(
    card: Stateful<Div>,
    item: &InstanceEntry,
    data: &DataEntities,
    order: &Rc<[Arc<str>]>,
) -> Stateful<Div> {
    let dragged = DraggedInstance {
        id: item.id,
        name: item.name.clone(),
        group: item.configuration.group.clone(),
    };
    let (name, group) = (item.name.clone(), item.configuration.group.clone());
    let (order, backend) = (order.clone(), data.backend_handle.clone());
    card.on_drag(dragged, |dragged, pointer, _, cx| {
        let preview = cx.new(|_| SimpleDragPreview {
            name: dragged.name.clone(),
        });
        cx.new(|_| DragPreview { preview, pointer })
    })
    .drag_over::<DraggedInstance>(|style, _, _, _| style.opacity(0.6))
    .on_drop(move |dragged: &DraggedInstance, _, cx| {
        if dragged.name == name {
            return;
        }
        InterfaceConfig::get_mut(cx).instance_order = moved(&order, &dragged.name, &name);
        if dragged.group != group {
            backend.send(MessageToBackend::MoveInstanceToGroup {
                instance_id: dragged.id,
                group: group.clone().unwrap_or_else(|| "".into()),
            });
        }
        cx.refresh_windows();
    })
}

/// `order` with `name` in the place that `target` has now.
fn moved(order: &[Arc<str>], name: &str, target: &str) -> Vec<Arc<str>> {
    let mut order = order.to_vec();
    let position = |wanted: &str| order.iter().position(|name| **name == *wanted);
    if let (Some(from), Some(to)) = (position(name), position(target)) {
        let name = order.remove(from);
        order.insert(to, name);
    }
    order
}

#[cfg(test)]
mod tests {
    use super::{moved, rename_in};

    #[test]
    fn a_new_name_replaces_the_one_of_a_deleted_instance() {
        let mut names = ["gone", "a", "b"].map(Into::into).to_vec();
        rename_in(&mut names, "a", "gone");
        assert_eq!(names.join(" "), "gone b");
        rename_in(&mut names, "other", "b");
        assert_eq!(names.join(" "), "gone b");
    }

    #[test]
    fn a_dragged_instance_takes_the_place_it_is_dropped_on() {
        let order = ["a", "b", "c", "d"].map(Into::into);
        let names = |order: Vec<std::sync::Arc<str>>| order.concat();
        assert_eq!(names(moved(&order, "a", "c")), "bcad");
        assert_eq!(names(moved(&order, "d", "b")), "adbc");
        assert_eq!(names(moved(&order, "gone", "b")), "abcd");
    }
}
