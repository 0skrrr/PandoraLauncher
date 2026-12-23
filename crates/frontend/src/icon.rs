use gpui_component::{Icon, IconNamed};
use gpui::*;

// `PandoraIcon` has one variant per file in assets/icons, written by build.rs.
include!(concat!(env!("OUT_DIR"), "/icons.rs"));

/// Set from the active theme's `icon-set`. Icons are drawn from assets/icons-pixel while it's on.
static PIXEL_ICONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_pixel_icons(pixel: bool) {
    PIXEL_ICONS.store(pixel, std::sync::atomic::Ordering::Relaxed);
}

/// The drawing of a saved icon path, such as `icons/carrot.svg`, in the active theme's icon set.
/// Saved paths always name the line drawing.
pub fn themed_icon_path(path: &str) -> SharedString {
    if PIXEL_ICONS.load(std::sync::atomic::Ordering::Relaxed) {
        pixel_drawing(path).unwrap_or(path).to_string().into()
    } else {
        path.to_string().into()
    }
}

impl IconNamed for PandoraIcon {
    fn path(self) -> SharedString {
        if PIXEL_ICONS.load(std::sync::atomic::Ordering::Relaxed) {
            self.pixel_path().into()
        } else {
            self.line_path().into()
        }
    }
}

impl RenderOnce for PandoraIcon {
    fn render(self, _: &mut Window, _cx: &mut App) -> impl IntoElement {
        Icon::new(self)
    }
}

impl PandoraIcon {
    pub fn pause_play(pause: bool) -> Self {
        if pause {
            Self::Pause
        } else {
            Self::Play
        }
    }
}
