use bridge::handle::BackendHandle;
use gpui::*;
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};
use schema::pandora_update::UpdatePrompt;

use crate::{
    component::pixel_button::{PixelButton as _, PxButtonKind},
    icon::PandoraIcon,
};

/// Set once there's a newer version of Pandora.
pub enum AppUpdate {
    /// Waits for the user to agree.
    Available(UpdatePrompt),
    /// Used from the next start on.
    Installed,
    /// Starts again as soon as this one has quit.
    Restarting,
}

impl Global for AppUpdate {}

/// The button in the title bar.
pub fn button(backend_handle: &BackendHandle, cx: &App) -> Option<AnyElement> {
    let button = match cx.try_global()? {
        AppUpdate::Available(update) => {
            let update = update.clone();
            let send = backend_handle.clone();
            Button::new("update")
                .label(t::system::update::available())
                .icon(PandoraIcon::Download)
                .on_click(move |_, window, cx| {
                    crate::modals::update_prompt::open_update_prompt(update.clone(), send.clone(), window, cx);
                })
        },
        AppUpdate::Installed => Button::new("restart")
            .label(t::system::update::restart())
            .icon(PandoraIcon::RefreshCcw)
            .on_click(|_, _, cx| {
                cx.set_global(AppUpdate::Restarting);
                cx.defer(crate::close_all_windows);
            }),
        AppUpdate::Restarting => return None,
    };
    Some(button.success().compact().small().ml_2().pixel(PxButtonKind::Primary).into_any_element())
}
