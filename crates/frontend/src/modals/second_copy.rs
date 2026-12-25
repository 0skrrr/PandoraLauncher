//! Starting an instance that is running already once more.

use bridge::instance::InstanceID;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, IndexPath, WindowExt, h_flex,
    select::{Select, SelectState},
    v_flex,
};

use crate::{
    component::{pixel_button::PxButton, pixel_dialog::PixelDialog, pixel_field::PixelField},
    entity::DataEntities,
    labelled, root,
};

struct SecondCopy {
    id: InstanceID,
    name: SharedString,
    data: DataEntities,
    accounts: Entity<SelectState<Vec<SharedString>>>,
}

/// Explains what can go wrong, and asks for the account.
pub fn open(id: InstanceID, name: SharedString, data: DataEntities, window: &mut Window, cx: &mut App) {
    let accounts = data.accounts.read(cx);
    let names: Vec<SharedString> =
        accounts.accounts.iter().map(|account| account.username.to_string().into()).collect();
    let preferred = data
        .instances
        .read(cx)
        .entries
        .get(&id)
        .and_then(|instance| instance.read(cx).configuration.preferred_account);
    let first_uses = preferred.or(accounts.selected_account_uuid);
    // A server doesn't let the same account in twice.
    let other = accounts.accounts.iter().position(|account| Some(account.uuid) != first_uses).unwrap_or(0);

    let accounts = cx.new(|cx| SelectState::new(names, Some(IndexPath::new(other)), window, cx));
    let view = cx.new(|_| SecondCopy {
        id,
        name,
        data,
        accounts,
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .pixel_title(t::second_copy::title(), cx)
            .line_height(rems(1.25))
            .child(view.clone())
    });
}

impl Render for SecondCopy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let only_one = self.data.accounts.read(cx).accounts.len() < 2;
        v_flex()
            .w_full()
            .gap_4()
            .child(t::second_copy::same_files())
            .child(t::second_copy::worlds())
            .child(labelled(
                t::second_copy::account(),
                v_flex()
                    .gap_1()
                    .child(Select::new(&self.accounts).pixel_field(cx))
                    .when(only_one, |this| {
                        this.child(div().text_color(cx.theme().muted_foreground).child(t::second_copy::one_account()))
                    }),
            ))
            .child(
                h_flex().justify_end().child(
                    PxButton::new("start-copy")
                        .primary()
                        .label(t::shell::start_another())
                        .on_click(cx.listener(|view, _, window, cx| {
                            let row = view.accounts.read(cx).selected_index(cx).map(|index| index.row);
                            let account = row.and_then(|row| {
                                view.data.accounts.read(cx).accounts.get(row).map(|account| account.uuid)
                            });
                            window.close_dialog(cx);
                            root::start_instance_as(view.id, view.name.clone(), account, None, &view.data, window, cx);
                        })),
                ),
            )
    }
}
