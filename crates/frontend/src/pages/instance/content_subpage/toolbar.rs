//! The row above an instance's content list, from the design system: no title (the tab and the
//! segmented control above already say what this is), no green buttons (Play is the page's one
//! primary action). Update all and Add are secondary buttons, Check for updates is a ghost one,
//! and the other places to add from sit in a menu beside Add.

use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    notification::NotificationType,
};

use super::{ContentType, InstanceContentSubpage};
use crate::{
    component::pixel_button::PxButton,
    icon::PandoraIcon,
    interface_config::{InterfaceConfig, PreferredAddContentSource},
};

impl InstanceContentSubpage {
    fn add_from_list(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        crate::modals::mod_list::open(
            self.instance,
            self.instance_loader,
            self.instance_version,
            self.backend_handle.clone(),
            window,
            cx,
        );
    }

    fn copy_as_text(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_list(false, window, cx);
    }

    fn copy_as_csv(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_list(true, window, cx);
    }

    fn copy_list(&mut self, csv: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.content.read(cx).clone() else {
            return;
        };
        let title = format!(
            "{} ({} {})",
            self.instance_name,
            self.instance_loader.pretty_name(),
            self.instance_version
        );
        let kind = match self.content_type {
            ContentType::Mods => "mod",
            ContentType::ResourcePacks => "resourcepack",
            ContentType::Shaders => "shader",
        };
        let list = if csv {
            crate::modals::mod_list::to_csv(kind, &content)
        } else {
            crate::modals::mod_list::to_text(&title, kind, &content)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(list));
        window.push_notification((NotificationType::Success, t::mod_list::copied()), cx);
    }

    fn link_files(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(content) = self.content.read(cx).clone() else {
            return;
        };
        let data = self.content_list.read(cx).delegate().data().clone();
        crate::modals::link_mod::open_all(self.instance, &content, &data, window, cx);
    }

    /// Always `Some`; the `Option` keeps the hook in `render` to one line.
    pub(super) fn render_toolbar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let source = InterfaceConfig::get(cx).preferred_add_content_source;
        let self_entity = cx.entity();
        let can_link = self
            .content
            .read(cx)
            .as_ref()
            .is_some_and(|content| content.iter().any(crate::modals::link_mod::can_link));

        let (add_label, add): (&'static str, PxButton) = match source {
            PreferredAddContentSource::Modrinth => (
                t::instance::content::install::from_modrinth(),
                PxButton::new("add").on_click(cx.listener(InstanceContentSubpage::add_from_modrinth)),
            ),
            PreferredAddContentSource::CurseForge => (
                t::instance::content::install::from_curseforge(),
                PxButton::new("add").on_click(cx.listener(InstanceContentSubpage::add_from_curseforge)),
            ),
            PreferredAddContentSource::File => (
                t::instance::content::install::from_file(),
                PxButton::new("add").on_click(cx.listener(InstanceContentSubpage::add_from_file)),
            ),
        };
        let add = add.icon(PandoraIcon::Plus).label(add_label);

        let more_sources = Button::new("add-sources")
            .ghost()
            .icon(PandoraIcon::ChevronDown)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                menu.item(
                    PopupMenuItem::new(t::instance::content::install::from_modrinth())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_modrinth)),
                )
                .item(
                    PopupMenuItem::new(t::instance::content::install::from_curseforge())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_curseforge)),
                )
                .item(
                    PopupMenuItem::new(t::instance::content::install::from_file())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_file)),
                )
                .item(
                    PopupMenuItem::new(t::mod_list::menu())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::add_from_list)),
                )
                .item(
                    PopupMenuItem::new(t::link_mod::menu())
                        .disabled(!can_link)
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::link_files)),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t::mod_list::copy())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::copy_as_text)),
                )
                .item(
                    PopupMenuItem::new(t::mod_list::copy_csv())
                        .on_click(window.listener_for(&self_entity, InstanceContentSubpage::copy_as_csv)),
                )
            });

        let check = PxButton::new("update-check")
            .ghost()
            .icon(PandoraIcon::RefreshCcw)
            .label(t::instance::content::update::check::label(false))
            .on_click({
                let backend_handle = self.backend_handle.clone();
                let instance_id = self.instance;
                move |_, window, cx| crate::root::start_update_check(instance_id, &backend_handle, window, cx)
            });

        let update_all = (!self.needs_update_check && self.update_count > 0).then(|| {
            PxButton::new("update-all")
                .icon(PandoraIcon::Download)
                .label(match self.content_type {
                    ContentType::Mods => t::instance::content::update_all_mods(self.update_count),
                    ContentType::ResourcePacks => t::instance::content::update_all_resourcepacks(self.update_count),
                    ContentType::Shaders => t::instance::content::update_all_shaders(self.update_count),
                })
                .on_click(cx.listener(|page, _, window, cx| {
                    if let Some(content) = page.content.read(cx).clone() {
                        let mods = content.iter().filter_map(|summary| {
                            summary
                                .update_all_status(page.instance_loader, page.instance_version.as_str())
                                .can_update()
                                .then_some((summary.id, summary.filename_hash))
                        });
                        crate::root::update_mods(page.instance, mods, &page.updating, &page.backend_handle, window, cx);
                        page.content_list.update(cx, |_, cx| cx.notify());
                    }
                }))
        });

        Some(
            h_flex()
                .gap_2()
                .mb_3()
                .child(check)
                .child(div().flex_1())
                .when_some(update_all, |this, button| this.child(button))
                .child(h_flex().gap_1().child(add).child(more_sources))
                .into_any_element(),
        )
    }
}
