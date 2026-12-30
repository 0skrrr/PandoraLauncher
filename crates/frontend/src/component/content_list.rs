use crate::component::pixel_button::{PixelButton as _, PxButtonKind};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bridge::{
    handle::BackendHandle,
    instance::{
        ContentSummary, ContentType, InstanceContentID, InstanceContentSummary, InstanceID, ModpackFilePath,
        UNKNOWN_CONTENT_SUMMARY,
    },
    message::MessageToBackend,
    modal_action::ModalAction,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme, Icon, IndexPath, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    list::{ListDelegate, ListItem, ListState},
    spinner::Spinner,
    v_flex,
};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use schema::{content::ContentSource, loader::Loader, mod_groups::ModGroup, text_component::FlatTextComponent};
use strum::IntoEnumIterator;
use ustr::Ustr;

use crate::{
    component::{
        error_alert::ErrorAlert,
        pixel::{display_font, keyboard_focus},
        pixel_toggle::PxToggle,
    },
    entity::DataEntities,
    icon::PandoraIcon,
    interface_config::{InstanceContentSortKey, InterfaceConfig},
    png_render_cache,
};

#[derive(Clone)]
struct ContentEntryChild {
    summary: Arc<ContentSummary>,
    parent_filename_hash: u64,
    parent: InstanceContentID,
    path: Arc<str>,
    filesize: u64,
    lowercase_search_keys: Arc<[Arc<str>]>,
    disabled_default: bool,
    enabled: bool,
    parent_enabled: bool,
    disabled_third_party_downloads: bool,
    is_missing: bool,
}

impl ContentEntryChild {
    pub fn compare_by(&self, other: &ContentEntryChild, key: InstanceContentSortKey) -> std::cmp::Ordering {
        match key {
            InstanceContentSortKey::Name => {
                let name_a = self.summary.name.as_deref().or(self.summary.id.as_deref()).unwrap_or(&*self.path);
                let name_b = other.summary.name.as_deref().or(other.summary.id.as_deref()).unwrap_or(&*other.path);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModId => {
                let name_a = self.summary.id.as_deref().or(self.summary.name.as_deref()).unwrap_or(&*self.path);
                let name_b = other.summary.id.as_deref().or(other.summary.name.as_deref()).unwrap_or(&*other.path);
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::Filename => {
                let name_a = &*self.path;
                let name_b = &*other.path;
                lexical_sort::natural_lexical_cmp(name_a, name_b)
            },
            InstanceContentSortKey::ModifiedTime => std::cmp::Ordering::Equal,
            InstanceContentSortKey::FileSize => self.filesize.cmp(&other.filesize).reverse(),
        }
    }
}

enum SummaryOrChild {
    Summary(InstanceContentSummary),
    Child(ContentEntryChild),
}

/// The mods of one group, under its name.
struct Section {
    /// An index in the groups, or their number for the mods without a group.
    group: usize,
    mods: usize,
    /// The mods, and the files of modpacks that a search found.
    rows: usize,
}

/// The switch that turns all mods of a group off, or on if none of them is.
pub struct GroupSwitch {
    pub content_ids: Vec<InstanceContentID>,
    /// How many of them are on.
    pub on: usize,
}

impl GroupSwitch {
    pub fn new<'a>(mods: impl Iterator<Item = &'a InstanceContentSummary>) -> Self {
        let mut this = Self {
            content_ids: Vec::new(),
            on: 0,
        };
        for summary in mods.filter(|summary| summary.can_toggle) {
            this.content_ids.push(summary.id);
            this.on += summary.enabled as usize;
        }
        this
    }

    pub fn toggle(self, id: impl Into<ElementId>, instance: InstanceID, backend_handle: BackendHandle) -> PxToggle {
        PxToggle::new(id)
            .checked(self.on > 0)
            .disabled(self.content_ids.is_empty())
            .on_click(move |enabled, _, cx| {
                cx.stop_propagation();
                backend_handle.send(MessageToBackend::SetContentEnabled {
                    id: instance,
                    content_ids: self.content_ids.clone(),
                    enabled: *enabled,
                });
            })
    }
}

pub struct ContentListDelegate {
    id: InstanceID,
    for_loader: Loader,
    for_version: Ustr,
    backend_handle: BackendHandle,
    data: DataEntities,
    sort_key: InstanceContentSortKey,
    enabled_first: bool,
    loading: bool,
    content: Vec<InstanceContentSummary>,
    searched: Option<Vec<SummaryOrChild>>,
    children: Vec<Vec<ContentEntryChild>>,
    /// All versions of the mods that have more than one, by the hash of the one that is used.
    versions: FxHashMap<u64, Rc<[InstanceContentSummary]>>,
    expanded: Arc<AtomicUsize>,
    confirming_delete: Arc<Mutex<FxHashSet<u64>>>,
    updating: Arc<Mutex<FxHashSet<u64>>>,
    last_query: SharedString,
    selected: FxHashSet<u64>,
    selected_range: FxHashSet<u64>,
    last_clicked_non_range: Option<u64>,
    /// Only shows these mods, if set.
    only: Option<std::collections::BTreeSet<String>>,
    /// Shows the mods under the names of these groups, if there are any.
    groups: Vec<ModGroup>,
    /// For each of `content`, its group as in [`Section::group`].
    content_groups: Vec<usize>,
    /// The groups that have something to show. Empty when not showing mods by group.
    sections: Vec<Section>,
}

impl ContentListDelegate {
    pub fn new(
        id: InstanceID,
        data: &DataEntities,
        for_loader: Loader,
        for_version: Ustr,
        sort_key: InstanceContentSortKey,
        enabled_first: bool,
        updating: Arc<Mutex<FxHashSet<u64>>>,
    ) -> Self {
        Self {
            id,
            for_loader,
            for_version,
            backend_handle: data.backend_handle.clone(),
            data: data.clone(),
            sort_key,
            enabled_first,
            loading: true,
            content: Vec::new(),
            searched: None,
            children: Vec::new(),
            versions: FxHashMap::default(),
            expanded: Arc::new(AtomicUsize::new(0)),
            confirming_delete: Default::default(),
            updating,
            last_query: SharedString::new_static(""),
            selected: FxHashSet::default(),
            selected_range: FxHashSet::default(),
            last_clicked_non_range: None,
            only: None,
            groups: Vec::new(),
            content_groups: Vec::new(),
            sections: Vec::new(),
        }
    }

    pub fn data(&self) -> &DataEntities {
        &self.data
    }

    /// Shows only the mods in `only`, if set, under the names of `groups`, if there are any.
    /// Takes effect with the next [`Self::set_content`].
    pub fn show_groups(&mut self, only: Option<std::collections::BTreeSet<String>>, groups: Vec<ModGroup>) {
        self.only = only;
        self.groups = groups;
        // This is an index, and the order changes.
        self.expanded.store(0, Ordering::Relaxed);
    }

    pub fn set_sort_options(&mut self, sort_key: InstanceContentSortKey, enabled_first: bool) {
        self.sort_key = sort_key;
        self.enabled_first = enabled_first;
    }

    pub fn render_summary(
        &self,
        summary: &InstanceContentSummary,
        selected: bool,
        expand_index: Option<usize>,
        cx: &mut Context<ListState<Self>>,
    ) -> ListItem {
        let icon = if let Some(png_icon) = summary.content_summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_mod.png".into())))
        };

        let (desc1, desc2) = create_descriptions(
            summary.content_summary.name.clone(),
            summary.content_summary.version_str.clone(),
            summary.content_summary.authors.clone(),
            summary.content_summary.rich_description.clone(),
            !summary.enabled,
            summary.filename.clone(),
            cx.theme().muted_foreground,
            self.versions.get(&summary.filename_hash).map(|versions| {
                crate::modals::mod_versions::menu(
                    self.id,
                    versions.clone(),
                    self.backend_handle.clone(),
                    cx.theme().muted_foreground,
                    {
                        let (summary, data) = (summary.clone(), self.data.clone());
                        let (updating, list) = (self.updating.clone(), cx.entity());
                        let id = self.id;
                        move |window, cx| {
                            let (updating, list) = (updating.clone(), list.clone());
                            crate::modals::change_version::open(id, &summary, &data, updating, list, window, cx);
                        }
                    },
                )
            }),
        );

        let id = self.id;
        let content_id = summary.id;
        let element_id = summary.filename_hash;

        let all_ids = self.all_versions(summary);
        let delete_button = if self.confirming_delete.lock().contains(&element_id) {
            let button = Button::new(("delete", element_id)).danger().icon(PandoraIcon::Check);
            let button = match summary.version_count {
                1 => button,
                count => button.label(t::mod_versions::delete_all(count)),
            };
            button.on_click({
                let backend_handle = self.backend_handle.clone();
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let delegate = this.delegate();
                    if delegate.is_selected(element_id) {
                        let content_ids = delegate
                            .content
                            .iter()
                            .filter(|summary| delegate.is_selected(summary.filename_hash))
                            .flat_map(|summary| delegate.all_versions(summary))
                            .collect();

                        backend_handle.send(MessageToBackend::DeleteContent { id, content_ids });
                    } else {
                        backend_handle.send(MessageToBackend::DeleteContent {
                            id,
                            content_ids: all_ids.clone(),
                        });
                    }
                })
            })
        } else {
            let confirming_delete = self.confirming_delete.clone();
            let backend_handle = self.backend_handle.clone();
            Button::new(("delete", element_id))
                .ghost()
                .icon(PandoraIcon::Trash2)
                .on_click(cx.listener(move |this, click: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let delegate = this.delegate();

                    // If quick_delete_mods is enabled and shift clicking, delete instantly
                    if InterfaceConfig::get(cx).quick_delete_mods && click.modifiers().shift {
                        if delegate.is_selected(element_id) {
                            let content_ids = delegate
                                .content
                                .iter()
                                .filter(|summary| delegate.is_selected(summary.filename_hash))
                                .flat_map(|summary| delegate.all_versions(summary))
                                .collect();

                            backend_handle.send(MessageToBackend::DeleteContent { id, content_ids });
                        } else {
                            backend_handle.send(MessageToBackend::DeleteContent {
                                id,
                                content_ids: all_ids.clone(),
                            });
                        }
                        return;
                    }

                    let mut confirming_delete = confirming_delete.lock();
                    confirming_delete.clear();
                    if delegate.is_selected(element_id) {
                        confirming_delete.extend(&delegate.selected);
                        confirming_delete.extend(&delegate.selected_range);
                    } else {
                        confirming_delete.insert(element_id);
                    }
                }))
        };

        let status = summary.update.status_if_matches(self.for_loader, self.for_version.as_str());
        let is_loading = self.updating.lock().contains(&element_id);
        let has_versions = summary.version_count > 1;
        let open_change_version = {
            let summary = summary.clone();
            let data = self.data.clone();
            let updating = self.updating.clone();
            let list = cx.entity();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                crate::modals::change_version::open(id, &summary, &data, updating.clone(), list.clone(), window, cx);
            }
        };
        let source_name = match summary.content_source {
            ContentSource::ModrinthProject { .. } | ContentSource::ModrinthUnknown => t::modrinth::name(),
            ContentSource::CurseforgeProject { .. } => t::curseforge::name(),
            _ => t::common::unknown(),
        };
        let update_button = match status {
            bridge::instance::ContentUpdateStatus::Unknown | bridge::instance::ContentUpdateStatus::ManualInstall => {
                if crate::modals::link_mod::can_link(summary) {
                    let (summary, data) = (summary.clone(), self.data.clone());
                    Some(
                        Button::new(("update", element_id))
                            .ghost()
                            .icon(PandoraIcon::FileQuestionMark)
                            .tooltip(t::link_mod::tooltip())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                let delegate = this.delegate();
                                let selected: Vec<_> = delegate
                                    .content
                                    .iter()
                                    .filter(|summary| delegate.is_selected(summary.filename_hash))
                                    .cloned()
                                    .collect();
                                if selected.len() > 1 && delegate.is_selected(element_id) {
                                    crate::modals::link_mod::open_all(id, &selected, &data, window, cx);
                                } else {
                                    crate::modals::link_mod::open_one(id, &summary, &data, window, cx);
                                }
                            })),
                    )
                } else if summary.content_source == ContentSource::Manual {
                    Some(
                        Button::new(("update", element_id))
                            .ghost()
                            .icon(PandoraIcon::FileQuestionMark)
                            .tooltip(t::instance::content::change_version::installed_manually()),
                    )
                } else {
                    Some(
                        Button::new(("update", element_id))
                            .ghost()
                            .icon(PandoraIcon::ArrowLeftRight)
                            .loading(is_loading)
                            .tooltip(t::instance::content::change_version::button(source_name))
                            .on_click(open_change_version.clone()),
                    )
                }
            },
            bridge::instance::ContentUpdateStatus::ErrorNotFound => Some(
                Button::new(("update", element_id))
                    .danger()
                    .icon(PandoraIcon::TriangleAlert)
                    .loading(is_loading)
                    .tooltip(t::instance::content::change_version::no_compatible_versions())
                    .on_click(open_change_version.clone()),
            ),
            bridge::instance::ContentUpdateStatus::ErrorInvalidHash => Some(
                Button::new(("update", element_id))
                    .danger()
                    .icon(PandoraIcon::TriangleAlert)
                    .loading(is_loading)
                    .tooltip(t::instance::content::update::check::invalid_hash_error())
                    .on_click(open_change_version.clone()),
            ),
            bridge::instance::ContentUpdateStatus::AlreadyUpToDate => Some(
                Button::new(("update", element_id))
                    .ghost()
                    .icon(PandoraIcon::ArrowLeftRight)
                    .loading(is_loading)
                    .tooltip(t::instance::content::change_version::up_to_date())
                    .on_click(open_change_version.clone()),
            ),
            bridge::instance::ContentUpdateStatus::Modrinth | bridge::instance::ContentUpdateStatus::Curseforge => {
                let updating = self.updating.clone();
                let backend_handle = self.backend_handle.clone();
                Some(
                    Button::new(("update", element_id))
                        .success()
                        .icon(PandoraIcon::Download)
                        .loading(is_loading)
                        .tooltip(t::instance::content::change_version::update_available(source_name))
                        .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                            cx.stop_propagation();

                            // With more versions, there it's decided which ones to keep.
                            if !click.modifiers().shift || has_versions {
                                open_change_version(click, window, cx);
                                return;
                            }

                            let delegate = this.delegate_mut();
                            if delegate.is_selected(element_id) {
                                let mods = delegate.content.iter().filter_map(|summary| {
                                    (delegate.is_selected(summary.filename_hash)
                                        && summary
                                            .update_all_status(delegate.for_loader, delegate.for_version.as_str())
                                            .can_update())
                                    .then_some((summary.id, summary.filename_hash))
                                });
                                crate::root::update_mods(id, mods, &updating, &backend_handle, window, cx);
                                delegate.selected.clear();
                                delegate.selected_range.clear();
                                delegate.last_clicked_non_range = None;
                            } else {
                                crate::root::update_single_mod(
                                    id,
                                    content_id,
                                    element_id,
                                    &updating,
                                    &backend_handle,
                                    window,
                                    cx,
                                );
                            }
                            cx.notify();
                        })),
                )
            },
        };

        let unzip_button = if summary.content_summary.extra.modpack_files().is_some() {
            Some(
                Button::new(("unzip", element_id))
                    .outline()
                    .icon(PandoraIcon::PackageOpen)
                    .tooltip(t::instance::content::unzip::tooltip())
                    .on_click({
                        let instance_id = self.id;
                        let content_id = summary.id;
                        let content_title = summary.filename.clone();
                        let backend_handle = self.backend_handle.clone();
                        move |_: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            crate::modals::unzip_modpack::open_unzip_modpack(
                                instance_id,
                                content_id,
                                &content_title,
                                backend_handle.clone(),
                                window,
                                cx,
                            );
                        }
                    })
                    .pixel(PxButtonKind::Secondary),
            )
        } else {
            None
        };

        let backend_handle = self.backend_handle.clone();

        let toggle_control = PxToggle::new(("toggle", element_id))
            .checked(summary.enabled)
            .disabled(!summary.can_toggle)
            .on_click(cx.listener(move |this, checked, window, cx| {
                cx.stop_propagation();
                window.prevent_default();

                let delegate = this.delegate();
                if delegate.is_selected(element_id) {
                    let content_ids = delegate
                        .content
                        .iter()
                        .filter_map(|summary| {
                            if delegate.is_selected(summary.filename_hash) {
                                Some(summary.id)
                            } else {
                                None
                            }
                        })
                        .collect();

                    backend_handle.send(MessageToBackend::SetContentEnabled {
                        id,
                        content_ids,
                        enabled: *checked,
                    });
                } else {
                    backend_handle.send(MessageToBackend::SetContentEnabled {
                        id,
                        content_ids: vec![content_id],
                        enabled: *checked,
                    });
                }
            }));

        let controls = if let Some(expand_index) = expand_index {
            let expand_icon = if self.expanded.load(Ordering::Relaxed) == expand_index {
                PandoraIcon::ArrowDown
            } else {
                PandoraIcon::ArrowRight
            };

            let expand_control = Button::new(("expand", element_id))
                .icon(expand_icon)
                .compact()
                .small()
                .info()
                .on_click({
                    let expanded = self.expanded.clone();
                    move |_, _, _| {
                        let value = expanded.load(Ordering::Relaxed);
                        if value == expand_index {
                            expanded.store(0, Ordering::Relaxed);
                        } else {
                            expanded.store(expand_index, Ordering::Relaxed);
                        }
                    }
                })
                .pixel(PxButtonKind::Secondary);

            expand_control.into_any_element()
        } else {
            div().flex_none().w(px(24.0)).into_any_element()
        };

        let mut item_content = h_flex()
            .gap_1()
            .child(controls)
            .child(
                icon.size_8()
                    .min_w_8()
                    .min_h_8()
                    .grayscale(!summary.enabled)
                    .when(!summary.enabled, |this| this.opacity(0.5)),
            )
            .line_height(rems(1.2))
            .child(desc1.pl_2().when(!summary.enabled, |this| this.opacity(0.5)))
            .when_some(desc2, |div, desc2| div.child(desc2.text_sm()))
            .border_1()
            .when(selected, |content| {
                content.border_color(cx.theme().selection).bg(cx.theme().selection.alpha(0.2))
            });

        let mut right_buttons = Vec::new();
        if let Some(unzip_button) = unzip_button {
            right_buttons.push(unzip_button.into_any_element());
        }
        if let Some(update_button) = update_button {
            right_buttons.push(update_button.into_any_element());
        }
        right_buttons.push(delete_button.into_any_element());
        right_buttons.push(toggle_control.into_any_element());
        item_content = item_content.child(
            h_flex()
                .flex_none()
                .ml_auto()
                .pl_2()
                .pr_4()
                .gap_1()
                .items_center()
                .children(right_buttons),
        );

        ListItem::new(("item", element_id)).p_1().child(item_content).on_click(cx.listener(
            move |this, click: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if click.standard_click() {
                    let delegate = this.delegate_mut();
                    delegate.confirming_delete.lock().clear();
                    if click.modifiers().shift
                        && let Some(from) = delegate.last_clicked_non_range
                    {
                        delegate.selected_range.clear();

                        if let Some(searched) = &delegate.searched {
                            let from_index = searched.iter().position(|element| match element {
                                SummaryOrChild::Summary(summary) => summary.filename_hash == from,
                                SummaryOrChild::Child(_) => false,
                            });

                            let Some(from_index) = from_index else {
                                return;
                            };

                            let to_index = searched.iter().position(|element| match element {
                                SummaryOrChild::Summary(summary) => summary.filename_hash == element_id,
                                SummaryOrChild::Child(_) => false,
                            });

                            let Some(to_index) = to_index else {
                                return;
                            };

                            let min_index = from_index.min(to_index);
                            let max_index = from_index.max(to_index);

                            for add in searched[min_index..=max_index].iter() {
                                match add {
                                    SummaryOrChild::Summary(summary) => {
                                        delegate.selected_range.insert(summary.filename_hash);
                                    },
                                    SummaryOrChild::Child(_) => {},
                                }
                            }
                        } else {
                            let from_index = delegate.content.iter().position(|element| element.filename_hash == from);

                            let Some(from_index) = from_index else {
                                return;
                            };

                            let to_index =
                                delegate.content.iter().position(|element| element.filename_hash == element_id);

                            let Some(to_index) = to_index else {
                                return;
                            };

                            let min_index = from_index.min(to_index);
                            let max_index = from_index.max(to_index);

                            for index in min_index..=max_index {
                                if delegate.is_open(delegate.content_groups[index], cx) {
                                    delegate.selected_range.insert(delegate.content[index].filename_hash);
                                }
                            }
                        }
                    } else if click.modifiers().secondary() || click.modifiers().shift {
                        // Cmd+Click (macos), Ctrl+Click (win/linux)

                        delegate.selected.extend(&delegate.selected_range);
                        delegate.selected_range.clear();

                        if delegate.selected.contains(&element_id) {
                            delegate.selected.remove(&element_id);
                        } else {
                            delegate.selected.insert(element_id);
                        }

                        delegate.last_clicked_non_range = Some(element_id);
                    } else {
                        delegate.selected_range.clear();
                        delegate.selected.clear();
                        delegate.selected.insert(element_id);
                        delegate.last_clicked_non_range = Some(element_id);
                    }
                }
            },
        ))
    }

    fn render_child_entry(&self, child: &ContentEntryChild, cx: &mut App) -> ListItem {
        let summary = &child.summary;
        let icon = if let Some(png_icon) = summary.png_icon.as_ref() {
            png_render_cache::render(png_icon.clone(), cx)
        } else {
            gpui::img(ImageSource::Resource(Resource::Embedded("images/default_mod.png".into())))
        };

        let mut hasher = DefaultHasher::new();
        child.parent_filename_hash.hash(&mut hasher);
        child.path.hash(&mut hasher);
        let element_id = hasher.finish();

        let enabled = child.enabled;
        let visually_enabled = enabled && child.parent_enabled && !child.disabled_third_party_downloads;

        let (desc1, desc2) = create_descriptions(
            summary.name.clone(),
            summary.version_str.clone(),
            summary.authors.clone(),
            summary.rich_description.clone(),
            !visually_enabled,
            child.path.clone(),
            cx.theme().muted_foreground,
            None,
        );

        let mut item_content = h_flex()
            .gap_1()
            .px_4()
            .child(
                PxToggle::new(("toggle", element_id))
                    .checked(enabled && !child.disabled_third_party_downloads)
                    .when_else(
                        child.is_missing || child.disabled_third_party_downloads,
                        |this| this.disabled(true),
                        |this| {
                            this.on_click({
                                let id = self.id;
                                let content_id = child.parent;
                                let child_id = child.summary.id.clone();
                                let child_name = child.summary.name.clone();
                                let path = child.path.clone();
                                let disabled_default = child.disabled_default;
                                let backend_handle = self.backend_handle.clone();
                                move |checked, window, cx| {
                                    cx.stop_propagation();
                                    window.prevent_default();

                                    backend_handle.send(MessageToBackend::SetContentChildEnabled {
                                        id,
                                        content_id,
                                        child_id: child_id.clone(),
                                        child_name: child_name.clone(),
                                        child_filename: path.clone(),
                                        disabled_default,
                                        enabled: *checked,
                                    });
                                }
                            })
                        },
                    ),
            )
            .child(icon.size_8().min_w_8().min_h_8().grayscale(!visually_enabled))
            .line_height(rems(1.2))
            .child(desc1.pl_2().when(!visually_enabled, |this| this.line_through()))
            .when_some(desc2, |div, desc2| {
                div.child(desc2.text_sm().when(!visually_enabled, |this| this.line_through()))
            });

        if child.disabled_third_party_downloads {
            item_content = item_content.child(
                ErrorAlert::new(
                    t::instance::content::blocked().into(),
                    t::instance::content::install::no_third_party_downloads().into(),
                )
                .w(Length::Auto),
            );
        } else if child.is_missing {
            item_content = item_content.child(
                Button::new("download")
                    .flex_none()
                    .label(t::instance::content::download())
                    .success()
                    .on_click({
                        let backend_handle = self.backend_handle.clone();
                        let id = self.id;
                        let content_id = child.parent;
                        move |_, window, cx| {
                            let modal_action = ModalAction::default();

                            backend_handle.send(MessageToBackend::DownloadContentChildren {
                                id,
                                content_id,
                                modal_action: modal_action.clone(),
                            });

                            crate::modals::generic::show_modal(
                                window,
                                cx,
                                t::instance::content::downloading_children().into(),
                                t::instance::content::error_downloading_children().into(),
                                modal_action,
                            );
                        }
                    })
                    .pixel(PxButtonKind::Primary),
            );
        }

        ListItem::new(("item", element_id)).p_1().child(item_content)
    }

    pub fn set_content(&mut self, new_content: &[InstanceContentSummary]) {
        let last_mods_len = self.content.len();

        struct Item {
            group: usize,
            modification: InstanceContentSummary,
            children: Vec<ContentEntryChild>,
        }

        let mut items = Vec::with_capacity(new_content.len());

        self.versions.clear();
        for modification in new_content.iter() {
            if modification.other_version {
                continue;
            }
            if modification.version_count > 1 {
                let versions = crate::modals::mod_versions::all(new_content, modification);
                self.versions.insert(modification.filename_hash, versions.into());
            }
            let key = crate::pages::instance::content_subpage::groups::key(modification);
            if self.only.as_ref().is_some_and(|only| !only.contains(&key)) {
                continue;
            }
            let group = self
                .groups
                .iter()
                .position(|group| group.mods.contains(&key))
                .unwrap_or(self.groups.len());

            let mut inner_children = Vec::new();

            let extra = &modification.content_summary.extra;
            let files = if let ContentType::ModrinthModpack { files, .. } = extra {
                Some(files)
            } else if let ContentType::CurseforgeModpack {
                unknown_files, files, ..
            } = &extra
            {
                for unknown_file in unknown_files.iter() {
                    let filename: Arc<str> = t::instance::content::file_id(unknown_file.file_id).into();

                    let lowercase_filename: Arc<str> = filename.to_ascii_lowercase().into();
                    let lowercase_search_keys = Arc::new([lowercase_filename]);

                    inner_children.push(ContentEntryChild {
                        summary: UNKNOWN_CONTENT_SUMMARY.clone(),
                        parent_filename_hash: modification.filename_hash,
                        parent: modification.id,
                        lowercase_search_keys,
                        path: filename,
                        filesize: 0,
                        disabled_default: false,
                        enabled: true,
                        parent_enabled: modification.enabled,
                        disabled_third_party_downloads: false,
                        is_missing: true,
                    });
                }

                Some(files)
            } else {
                None
            };

            if let Some(files) = files {
                for file in files.iter() {
                    if let ModpackFilePath::Path(path) = &file.path
                        && !path.starts_with("mods")
                        && !path.starts_with("resourcepacks")
                        && !path.starts_with("shaderpacks")
                    {
                        continue;
                    }

                    let summary = file.summary.clone();

                    let mut id = None;
                    let mut name = None;

                    if let Some(content_summary) = &summary {
                        id = content_summary.id.as_ref().map(|s| &**s);
                        name = content_summary.name.as_ref().map(|s| &**s);
                    }

                    let enabled =
                        modification
                            .disabled_children
                            .is_enabled(file.default_disabled, id, name, file.path.as_str());

                    let is_missing = summary.is_none();
                    let summary = summary.unwrap_or(UNKNOWN_CONTENT_SUMMARY.clone());

                    let lowercase_filename: Arc<str> = file.path.as_str().to_ascii_lowercase().into();

                    let lowercase_search_keys = summary
                        .id
                        .clone()
                        .into_iter()
                        .chain(summary.name.clone().into_iter())
                        .chain(std::iter::once(lowercase_filename))
                        .collect();

                    let filesize = match &file.source {
                        bridge::instance::ModpackFileSource::DownloadUrl { size, .. } => *size as u64,
                        bridge::instance::ModpackFileSource::DownloadCurseforge { .. } => 0,
                        bridge::instance::ModpackFileSource::Builtin { bytes } => bytes.len() as u64,
                    };

                    inner_children.push(ContentEntryChild {
                        summary,
                        parent_filename_hash: modification.filename_hash,
                        parent: modification.id,
                        lowercase_search_keys,
                        path: file.path.as_str().into(),
                        filesize,
                        disabled_default: file.default_disabled,
                        enabled,
                        parent_enabled: modification.enabled,
                        disabled_third_party_downloads: file.disabled_third_party_downloads,
                        is_missing,
                    });
                }
            }

            items.push(Item {
                group,
                modification: modification.clone(),
                children: inner_children,
            });
        }

        let enabled_first = self.enabled_first;
        let sort_key = self.sort_key;

        items.sort_by(|a, b| {
            let ordering = a.group.cmp(&b.group).then(a.children.len().cmp(&b.children.len()).reverse());
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }

            if enabled_first && a.modification.enabled != b.modification.enabled {
                return b.modification.enabled.cmp(&a.modification.enabled);
            }

            let ordering = sort_key.compare(&a.modification, &b.modification);
            if ordering != std::cmp::Ordering::Equal {
                return ordering;
            }

            for key in InstanceContentSortKey::iter() {
                if key == sort_key {
                    continue;
                }

                let ordering = key.compare(&a.modification, &b.modification);
                if ordering != std::cmp::Ordering::Equal {
                    return ordering;
                }
            }

            return std::cmp::Ordering::Equal;
        });

        for item in &mut items {
            item.children.sort_by(|a, b| {
                if enabled_first && a.enabled != b.enabled {
                    return b.enabled.cmp(&a.enabled);
                }

                let ordering = a.compare_by(b, sort_key);
                if ordering != std::cmp::Ordering::Equal {
                    return ordering;
                }

                for key in InstanceContentSortKey::iter() {
                    if key == sort_key {
                        continue;
                    }

                    let ordering = a.compare_by(b, key);
                    if ordering != std::cmp::Ordering::Equal {
                        return ordering;
                    }
                }

                return std::cmp::Ordering::Equal;
            });
        }

        self.content_groups = items.iter().map(|i| i.group).collect();
        let mods: Vec<_> = items.iter().map(|i| i.modification.clone()).collect();
        let children: Vec<_> = items.into_iter().map(|i| i.children).collect();

        let mut updating = self.updating.lock();
        if !updating.is_empty() {
            let ids: FxHashSet<u64> = mods.iter().map(|summary| summary.filename_hash).collect();
            updating.retain(|id| ids.contains(&id));
        }
        drop(updating);

        self.loading = false;
        self.content = mods.clone();
        self.children = children;
        self.searched = None;
        self.confirming_delete.lock().clear();
        if last_mods_len != self.content.len() {
            self.expanded.store(0, Ordering::Release);
        }
        let _ = self.actual_perform_search(&self.last_query.clone());
    }

    fn actual_perform_search(&mut self, query: &str) {
        let query = query.trim_ascii();

        self.last_clicked_non_range = None;

        if query.is_empty() {
            self.last_query = SharedString::new_static("");
            self.searched = None;
            self.sections = self.make_sections(self.content_groups.iter().map(|group| (*group, 1)));
            return;
        }

        self.last_query = SharedString::new(query);

        let query = query.to_lowercase();

        let mut searched = Vec::new();
        let mut found = Vec::new();

        for ((m, children), group) in self.content.iter().zip(self.children.iter()).zip(self.content_groups.iter()) {
            let mut parent_added = false;
            let before = searched.len();

            if m.lowercase_search_keys.iter().any(|f| f.contains(&query)) {
                parent_added = true;
                searched.push(SummaryOrChild::Summary(m.clone()));
            }

            for child in children {
                if child.lowercase_search_keys.iter().any(|f| f.contains(&query)) {
                    if !parent_added {
                        parent_added = true;
                        searched.push(SummaryOrChild::Summary(m.clone()));
                    }

                    searched.push(SummaryOrChild::Child(child.clone()));
                }
            }

            if searched.len() > before {
                found.push((*group, searched.len() - before));
            }
        }

        self.sections = self.make_sections(found.into_iter());
        self.searched = Some(searched);
    }

    /// Makes the sections from the group and the number of rows of each mod, in the order they're shown.
    fn make_sections(&self, mods: impl Iterator<Item = (usize, usize)>) -> Vec<Section> {
        let mut sections: Vec<Section> = Vec::new();
        if self.groups.is_empty() {
            return sections;
        }
        for (group, rows) in mods {
            match sections.last_mut() {
                Some(section) if section.group == group => {
                    section.mods += 1;
                    section.rows += rows;
                },
                _ => sections.push(Section { group, mods: 1, rows }),
            }
        }
        sections
    }

    /// The number of rows in a section, with the files of the modpack that is expanded.
    fn section_rows(&self, section: usize) -> usize {
        let Some(rows) = self.sections.get(section).map(|section| section.rows) else {
            return 0;
        };
        let expanded = self.expanded.load(Ordering::Relaxed);
        if self.searched.is_some() || expanded == 0 || self.content_groups[expanded - 1] != self.sections[section].group
        {
            return rows;
        }
        rows + self.children[expanded - 1].len()
    }

    /// What the config remembers a group by, which is empty for the mods without a group.
    fn group_name(&self, group: usize) -> &str {
        self.groups.get(group).map_or("", |group| &group.name)
    }

    /// Whether the mods of a group are shown, and not just its name. A search looks in all groups.
    fn is_open(&self, group: usize, cx: &App) -> bool {
        self.groups.is_empty()
            || self.searched.is_some()
            || !InterfaceConfig::get(cx).instance_mod_groups_closed.contains(self.group_name(group))
    }

    /// Whether any of the groups that are shown is open, or `None` if there is nothing to open or close.
    pub fn any_group_open(&self, cx: &App) -> Option<bool> {
        if self.sections.is_empty() || self.searched.is_some() {
            return None;
        }
        Some(self.sections.iter().any(|section| self.is_open(section.group, cx)))
    }

    pub fn set_all_groups_open(&mut self, open: bool, cx: &mut App) {
        let groups: Vec<_> = self.sections.iter().map(|section| section.group).collect();
        for group in groups {
            self.set_group_open(group, open, cx);
        }
    }

    fn set_group_open(&mut self, group: usize, open: bool, cx: &mut App) {
        let name = self.group_name(group).to_string();
        let closed = &mut InterfaceConfig::get_mut(cx).instance_mod_groups_closed;
        if open {
            closed.remove(&name);
            return;
        }
        closed.insert(name);

        // Mods that can't be seen shouldn't be changed or deleted along with the selected ones.
        let mut confirming_delete = self.confirming_delete.lock();
        for (summary, _) in self.content.iter().zip(&self.content_groups).filter(|(_, of)| **of == group) {
            let id = summary.filename_hash;
            self.selected.remove(&id);
            self.selected_range.remove(&id);
            confirming_delete.remove(&id);
            self.last_clicked_non_range.take_if(|last| *last == id);
        }
    }

    /// Turns all mods of a group off, or on if none of them is.
    fn group_switch(&self, group: usize, muted: Hsla) -> Div {
        let mods = self
            .content
            .iter()
            .zip(&self.content_groups)
            .filter(|(_, of)| **of == group)
            .map(|(mods, _)| mods);
        let switch = GroupSwitch::new(mods);
        h_flex()
            .ml_auto()
            .pr(px(13.0))
            .gap_2()
            .when(switch.on > 0 && switch.on < switch.content_ids.len(), |this| {
                this.child(
                    div()
                        .text_color(muted)
                        .child(t::mod_groups::on_count(switch.on, switch.content_ids.len())),
                )
            })
            .child(switch.toggle(("group-toggle", group), self.id, self.backend_handle.clone()))
    }

    fn is_selected(&self, element_id: u64) -> bool {
        self.selected.contains(&element_id) || self.selected_range.contains(&element_id)
    }

    /// The ids of all versions of a mod, which are deleted together.
    fn all_versions(&self, summary: &InstanceContentSummary) -> Vec<InstanceContentID> {
        match self.versions.get(&summary.filename_hash) {
            Some(versions) => versions.iter().map(|version| version.id).collect(),
            None => vec![summary.id],
        }
    }

    pub fn selected_content(&self) -> impl Iterator<Item = &InstanceContentSummary> {
        self.content.iter().filter(|summary| self.is_selected(summary.filename_hash))
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selected_range.clear();
        self.last_clicked_non_range = None;
        self.confirming_delete.lock().clear();
    }

    pub fn select_all(&mut self, cx: &App) {
        self.clear_selection();

        if let Some(searched) = &self.searched {
            for element in searched {
                if let SummaryOrChild::Summary(summary) = element {
                    self.selected.insert(summary.filename_hash);
                }
            }
        } else {
            for (summary, group) in self.content.iter().zip(&self.content_groups) {
                if self.is_open(*group, cx) {
                    self.selected.insert(summary.filename_hash);
                }
            }
        }
    }
}

impl ListDelegate for ContentListDelegate {
    type Item = ListItem;

    fn sections_count(&self, _cx: &App) -> usize {
        self.sections.len().max(1)
    }

    fn render_section_header(
        &mut self,
        section: usize,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let section = self.sections.get(section)?;
        let (group, mods) = (section.group, section.mods);
        let name = self
            .groups
            .get(group)
            .map_or(t::mod_groups::no_group().into(), |group| SharedString::from(group.name.clone()));
        let open = self.is_open(group, cx);
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().list_hover;
        let count = div().text_color(muted).child(mods.to_string());
        let id = ElementId::from(("mod-group", group));
        let header = h_flex()
            .size_full()
            .px_2()
            .gap_2()
            .font_family(display_font(cx))
            .font_weight(FontWeight::MEDIUM);
        // Not for the mods without a group, and not while a search only shows some of the mods.
        let switch = (group < self.groups.len() && self.searched.is_none()).then(|| self.group_switch(group, muted));
        let header = if self.searched.is_some() {
            header.child(name).child(count).into_any_element()
        } else {
            let arrow = if open {
                PandoraIcon::ChevronDown
            } else {
                PandoraIcon::ChevronRight
            };
            keyboard_focus(header.id(id.clone()), id, window, cx)
                .role(Role::Button)
                .aria_expanded(open)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(arrow).text_color(muted))
                .child(name)
                .child(count)
                .children(switch)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.delegate_mut().set_group_open(group, !open, cx);
                    cx.notify();
                }))
                .into_any_element()
        };
        Some(div().h(px(36.0)).pt_1().child(header))
    }

    fn show_empty_sections(&self, _cx: &App) -> bool {
        !self.sections.is_empty()
    }

    fn items_count(&self, section: usize, cx: &App) -> usize {
        if !self.sections.is_empty() {
            let open = self.sections.get(section).is_some_and(|section| self.is_open(section.group, cx));
            return if open { self.section_rows(section) } else { 0 };
        }

        if let Some(searched) = &self.searched {
            return searched.len();
        }

        let expanded = self.expanded.load(Ordering::Relaxed);
        if expanded > 0 {
            self.content.len() + self.children[expanded - 1].len()
        } else {
            self.content.len()
        }
    }

    fn loading(&self, _cx: &App) -> bool {
        self.loading
    }

    fn render_loading(&mut self, _window: &mut Window, cx: &mut Context<ListState<Self>>) -> impl IntoElement {
        v_flex()
            .w_full()
            .h_1_2()
            .items_center()
            .justify_center()
            .child(Spinner::new().color(cx.theme().muted_foreground).with_size(px(36.0)))
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let mut index = ix.row + (0..ix.section).map(|section| self.section_rows(section)).sum::<usize>();

        if let Some(searched) = &self.searched {
            let item = searched.get(index)?;
            match item {
                SummaryOrChild::Summary(instance_mod_summary) => {
                    let selected = self.is_selected(instance_mod_summary.filename_hash);
                    return Some(self.render_summary(instance_mod_summary, selected, None, cx));
                },
                SummaryOrChild::Child(mod_entry_child) => {
                    return Some(self.render_child_entry(mod_entry_child, cx));
                },
            }
        }

        let expanded = self.expanded.load(Ordering::Relaxed);

        if expanded > 0 && index >= expanded {
            if let Some(child) = self.children[expanded - 1].get(index - expanded) {
                return Some(self.render_child_entry(child, cx));
            }
            index -= self.children[expanded - 1].len();
        }

        let summary = self.content.get(index)?;
        let selected = self.is_selected(summary.filename_hash);

        let expand_index = if self.children[index].is_empty() {
            None
        } else {
            Some(index + 1)
        };
        Some(self.render_summary(summary, selected, expand_index, cx))
    }

    fn set_selected_index(&mut self, _ix: Option<IndexPath>, _window: &mut Window, _cx: &mut Context<ListState<Self>>) {
    }

    fn perform_search(&mut self, query: &str, _window: &mut Window, _cx: &mut Context<ListState<Self>>) -> Task<()> {
        self.actual_perform_search(query);
        Task::ready(())
    }
}

fn create_descriptions(
    name: Option<Arc<str>>,
    version: Arc<str>,
    authors: Arc<str>,
    rich_description: Option<Arc<FlatTextComponent>>,
    grayscale: bool,
    filename: Arc<str>,
    secondary: Hsla,
    version_menu: Option<AnyElement>,
) -> (Div, Option<Div>) {
    if name.is_none() && authors.is_empty() && version_menu.is_none() {
        if let Some(rich_description) = rich_description {
            let styled_text = super::create_styled_text(&*rich_description, grayscale);

            let description1 = v_flex()
                .min_w_2_5()
                .gap_2()
                .truncate()
                .line_height(relative(1.0))
                .child(SharedString::from(filename))
                .child(div().h_8().whitespace_normal().line_clamp(2).child(styled_text)); // Every row is as high as the first one
            return (description1, None);
        }

        let description1 = v_flex()
            .min_w_1_5()
            .truncate()
            .child(SharedString::from(filename))
            .child(div().text_color(secondary).child(SharedString::from(version)));
        return (description1, None);
    }

    let version = version_menu
        .unwrap_or_else(|| div().text_color(secondary).child(SharedString::from(version)).into_any_element());
    let description1 = v_flex()
        .min_w_1_5()
        .truncate()
        .child(SharedString::from(name.clone().unwrap_or(filename.clone())))
        .child(version);

    let mut description2 = v_flex()
        .flex_1()
        .min_w_1_5()
        .truncate()
        .text_color(secondary)
        .child(SharedString::from(authors));

    if name.is_some() {
        description2 = description2.child(SharedString::from(filename));
    }

    (description1, Some(description2))
}
