//! Browse is one place with two sources. This switch sits in the title bar of the Modrinth and
//! CurseForge pages and keeps the instance you're adding to when you change source.

use bridge::instance::InstanceID;
use gpui::*;

use crate::{component::pixel_tabs::PxSegmented, entity::DataEntities, root, ui::PageType};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Modrinth,
    Curseforge,
}

pub fn switch(current: Source, install_for: Option<InstanceID>, data: &DataEntities, cx: &App) -> AnyElement {
    let installing_for: Option<SharedString> =
        install_for.and_then(|id| data.instances.read(cx).entries.get(&id).map(|entry| entry.read(cx).name.clone()));
    let breadcrumbs: Vec<PageType> = match &installing_for {
        Some(name) => vec![PageType::Instances, PageType::InstancePage { name: name.clone() }],
        None => Vec::new(),
    };

    PxSegmented::new("browse-source")
        .item(t::modrinth::name(), None)
        .item(t::curseforge::name(), None)
        .selected(if current == Source::Modrinth { 0 } else { 1 })
        .on_select(move |index, window, cx| {
            let target = if index == 0 {
                Source::Modrinth
            } else {
                Source::Curseforge
            };
            if target == current {
                return;
            }
            let installing_for = installing_for.clone();
            let page = match target {
                Source::Modrinth => PageType::Modrinth { installing_for },
                Source::Curseforge => PageType::Curseforge { installing_for },
            };
            root::switch_page(page, &breadcrumbs, window, cx);
        })
        .into_any_element()
}
