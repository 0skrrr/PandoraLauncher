//! Instance cards on the Instances page, drawn like the cards on Home: art, name, loader and
//! version, and a quiet Play. Clicking the card opens the instance; its ••• menu and a right-click
//! have the other actions, and dragging it changes the order.

use std::{rc::Rc, sync::Arc};

use bridge::{instance::InstanceStatus, message::MessageToBackend};
use gpui::*;
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{ContextMenuExt, DropdownMenu},
    v_flex,
};

use crate::{
    component::{
        pixel::{keyboard_focus, token_color, token_px},
        pixel_button::PxButton,
    },
    entity::{DataEntities, instance::InstanceEntry},
    icon::PandoraIcon,
    instance_menu,
    pages::home_page::{art, card_frame, loader_and_version, open_instance},
    root,
};

/// The card for `item`. `None` keeps the old card.
pub fn render(
    item: &InstanceEntry,
    data: &DataEntities,
    order: &Rc<[Arc<str>]>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    let index = item.id.index;
    let text = token_color("text", cx).unwrap_or(gpui_component::ActiveTheme::theme(cx).foreground);
    let faint = token_color("text-faint", cx).unwrap_or(gpui_component::ActiveTheme::theme(cx).muted_foreground);
    let space_4 = token_px("space-4", 16.0, cx);
    let group: SharedString = format!("instance-card-{index}").into();

    let menu = Button::new(("instance-card-menu", index))
        .ghost()
        .small()
        .icon(PandoraIcon::Ellipsis)
        .dropdown_menu_with_anchor(Anchor::TopRight, {
            let instance = item.clone();
            let data = data.clone();
            move |menu, _, cx| instance_menu::build(menu, &instance, &data, cx)
        });

    let content = v_flex()
        .p(space_4)
        .gap(px(10.0))
        .child(h_flex().items_start().child(art(item, 56, cx)).child(div().flex_1()).child(menu))
        .child(
            v_flex()
                .child(
                    div()
                        .text_color(text)
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .child(item.name.clone()),
                )
                .child(div().text_sm().text_color(faint).truncate().child(loader_and_version(item))),
        )
        .child(h_flex().child(play_button(item, data)));

    let card = card_frame(cx).render(group.clone(), content, cx).id(group.clone());
    let card = keyboard_focus(card, group.clone().into(), window, cx);
    Some(
        div().flex_1().w_full().min_w_56().child(
            instance_menu::reorderable(card, item, data, order)
                .group(group)
                .cursor_pointer()
                .on_click(open_instance(item.name.clone()))
                .context_menu({
                    let (instance, data) = (item.clone(), data.clone());
                    move |menu, _, cx| instance_menu::build(menu, &instance, &data, cx)
                }),
        ),
    )
}

/// Play, Starting or Stop for `item`, in the secondary style: the page's one primary button is
/// New instance.
fn play_button(item: &InstanceEntry, data: &DataEntities) -> PxButton {
    let index = item.id.index;
    let id = item.id;
    let name = item.name.clone();
    let data = data.clone();
    match item.status {
        InstanceStatus::NotRunning => PxButton::new(("instance-card-play", index))
            .icon(PandoraIcon::Play)
            .label(t::shell::play())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                root::start_instance(id, name.clone(), None, &data, window, cx);
            }),
        InstanceStatus::Launching => PxButton::new(("instance-card-play", index))
            .icon(PandoraIcon::Loader)
            .label(t::instance::start::starting())
            .disabled(true),
        InstanceStatus::Running | InstanceStatus::Stopping => {
            let backend_handle = data.backend_handle.clone();
            PxButton::new(("instance-card-play", index))
                .danger()
                .icon(PandoraIcon::Close)
                .label(t::shell::stop())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    backend_handle.send(MessageToBackend::KillInstance { id });
                })
        },
    }
}
