//! Report a bug and Join the Discord, which used to sit at the bottom of the main sidebar.
//! The design system keeps the sidebar to four places, so they live here now.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::h_flex;

use crate::{component::pixel_button::PxButton, icon::PandoraIcon};

pub(super) fn render() -> impl IntoElement {
    let discord_invite = option_env!("DISCORD_INVITE").unwrap_or("https://pandora.moulberry.com/discord");
    h_flex()
        .gap_1()
        .child(
            PxButton::new("settings-report-bug")
                .ghost()
                .icon(PandoraIcon::Bug)
                .on_click(|_, window, cx| crate::ui::open_bug_report_url(window, cx)),
        )
        .when(!discord_invite.is_empty(), |this| {
            this.child(
                PxButton::new("settings-discord")
                    .ghost()
                    .icon(PandoraIcon::Discord)
                    .on_click(move |_, _, cx| cx.open_url(discord_invite)),
            )
        })
}
