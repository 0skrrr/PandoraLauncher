//! Searches CurseForge for Bedrock Edition: add-ons, texture packs, skins, maps and scripts.

use std::{ops::Range, sync::Arc, time::Duration};

use bridge::meta::MetadataRequest;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Icon, IndexPath, h_flex,
    input::{Input, InputEvent, InputState},
    scroll::Scrollbar,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    skeleton::Skeleton,
    v_flex,
};
use schema::curseforge::{
    CurseforgeBedrockClassId, CurseforgeHit, CurseforgeSearchRequest, CurseforgeSearchResult, CurseforgeSortField,
    MINECRAFT_BEDROCK_GAME_ID,
};
use strum::IntoEnumIterator;

use crate::{
    component::{
        error_alert::ErrorAlert,
        pixel::{Frame, FrameColors, token_color, token_px},
        pixel_button::PxButton,
        pixel_field::PixelField,
        pixel_tabs::PxSegmented,
    },
    entity::{
        DataEntities,
        metadata::{AsMetadataResult, FrontendMetadata, FrontendMetadataResult, FrontendMetadataState},
    },
    format_downloads,
    icon::PandoraIcon,
    pages::page::Page,
};

const PAGE_SIZE: u32 = 20;
/// CurseForge doesn't answer for results after this.
const MAX_RESULTS: u64 = 10_000;
const ROW_HEIGHT: f32 = 100.0;
const SORTS: [CurseforgeSortField; 3] = [
    CurseforgeSortField::Popularity,
    CurseforgeSortField::Downloads,
    CurseforgeSortField::LastUpdated,
];

pub struct BedrockBrowsePage {
    data: DataEntities,
    class: CurseforgeBedrockClassId,
    categories: Entity<SelectState<SearchableVec<SharedString>>>,
    category: Option<u32>,
    sort: CurseforgeSortField,
    search: Entity<InputState>,
    last_search: Arc<str>,
    hits: Vec<CurseforgeHit>,
    total: u64,
    /// The hits are of the search before this one, until its results are here.
    outdated: bool,
    error: Option<SharedString>,
    scroll: UniformListScrollHandle,
    images: Entity<RetainAllImageCache>,
    loading: Option<Subscription>,
    _typing: Task<()>,
    _retry: Task<()>,
    _search_subscription: Subscription,
    _category_subscription: Subscription,
}

impl BedrockBrowsePage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t::bedrock::search()).clean_on_escape());
        let _search_subscription = cx.subscribe(&search, Self::on_search);
        let class = CurseforgeBedrockClassId::default();
        let categories = cx
            .new(|cx| SelectState::new(category_names(class), Some(IndexPath::default()), window, cx).searchable(true));
        let _category_subscription = cx.subscribe(&categories, Self::on_category);
        let mut page = Self {
            data: data.clone(),
            class,
            categories,
            category: None,
            sort: Default::default(),
            search,
            last_search: "".into(),
            hits: Vec::new(),
            total: 0,
            outdated: false,
            error: None,
            scroll: UniformListScrollHandle::new(),
            images: RetainAllImageCache::new(cx),
            loading: None,
            _typing: Task::ready(()),
            _retry: Task::ready(()),
            _search_subscription,
            _category_subscription,
        };
        page.load_more(cx);
        page
    }

    fn on_search(&mut self, search: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        let InputEvent::Change = event else { return };
        let text = search.read(cx).text().to_string();
        if *self.last_search == *text.trim() {
            return;
        }
        self.last_search = text.trim().into();
        // Not a request for every letter.
        self._typing = cx.spawn(async |page, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            _ = page.update(cx, |page, cx| page.reload(cx));
        });
    }

    fn on_category(
        &mut self,
        _: Entity<SelectState<SearchableVec<SharedString>>>,
        event: &SelectEvent<SearchableVec<SharedString>>,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(name) = event;
        let category = categories(self.class)
            .iter()
            .find(|(known, _)| name.as_deref() == Some(*known))
            .map(|(_, id)| *id);
        if self.category != category {
            self.category = category;
            self.reload(cx);
        }
    }

    fn set_class(&mut self, class: CurseforgeBedrockClassId, window: &mut Window, cx: &mut Context<Self>) {
        if self.class == class {
            return;
        }
        self.class = class;
        self.category = None;
        self.categories.update(cx, |state, cx| {
            state.set_items(category_names(class), window, cx);
            state.set_selected_index(Some(IndexPath::default()), window, cx);
        });
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.outdated = true;
        self.loading = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load_more(cx);
        cx.notify();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self._retry = Task::ready(());
        let request = CurseforgeSearchRequest {
            game_id: MINECRAFT_BEDROCK_GAME_ID,
            class_id: self.class as u32,
            category_ids: self.category.map(|id| format!("[\"{id}\"]").into()),
            game_version: None,
            search_filter: (!self.last_search.is_empty()).then(|| self.last_search.clone()),
            mod_loader_types: None,
            sort_field: self.sort as u32,
            index: if self.outdated { 0 } else { self.hits.len() as u32 },
            page_size: PAGE_SIZE,
        };
        let results = FrontendMetadata::request(&self.data.metadata, MetadataRequest::CurseforgeSearch(request), cx);
        // Setting this forgets a search that is still going on.
        self.loading = Some(cx.observe(&results, |page, results, cx| page.take_results(&results, cx)));
        self.take_results(&results, cx);
    }

    fn take_results(&mut self, results: &Entity<FrontendMetadataState>, cx: &mut Context<Self>) {
        let result: FrontendMetadataResult<CurseforgeSearchResult> = results.read(cx).result();
        if matches!(result, FrontendMetadataResult::Loading) {
            return;
        }
        if std::mem::take(&mut self.outdated) {
            self.hits.clear();
            self.total = 0;
        }
        match result {
            FrontendMetadataResult::Loading => {},
            FrontendMetadataResult::Loaded(result) => {
                self.hits.extend(result.data.iter().cloned().map(|mut hit| {
                    hit.summary = hit.summary.replace('\n', " ").into();
                    hit
                }));
                let is_last = result.data.is_empty() || self.hits.len() as u64 + u64::from(PAGE_SIZE) > MAX_RESULTS;
                self.total = if is_last {
                    self.hits.len() as u64
                } else {
                    result.pagination.total_count
                };
            },
            FrontendMetadataResult::Error(error, alive) => {
                self.error = Some(error);
                if let Some(alive) = alive {
                    self._retry = cx.spawn(async move |page, cx| {
                        alive.await_notification().await;
                        _ = page.update(cx, |page, cx| {
                            page.load_more(cx);
                            cx.notify();
                        });
                    });
                }
            },
        }
        self.loading = None;
        cx.notify();
    }

    fn render_rows(&mut self, visible: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let is_end_visible = visible.end > self.hits.len();
        let rows = visible
            .map(|index| {
                let row = div().h(px(ROW_HEIGHT)).w_full().pb(px(12.0)).pr(px(20.0));
                match (self.hits.get(index), &self.error) {
                    (Some(hit), _) => row.child(self.render_hit(index, hit, cx)),
                    (None, Some(error)) => row.child(ErrorAlert::new(
                        t::instance::content::requesting_from_error("CurseForge").into(),
                        error.clone(),
                    )),
                    (None, None) => row.child(Skeleton::new().size_full()),
                }
            })
            .collect();
        if is_end_visible && self.loading.is_none() && self.error.is_none() {
            self.load_more(cx);
        }
        rows
    }

    fn render_hit(&self, index: usize, hit: &CurseforgeHit, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let colors = FrameColors {
            fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
            border: Some(token_color("border", cx).unwrap_or(theme.border)),
            bevel_top: token_color("bevel-light", cx),
            bevel_bottom: None,
        };
        let image = match &hit.logo {
            Some(logo) if !logo.thumbnail_url.is_empty() => img(SharedUri::from(logo.thumbnail_url.clone()))
                .with_fallback(|| Skeleton::new().size_16().into_any_element()),
            _ => img(ImageSource::Resource(Resource::Embedded("images/default_mod.png".into()))),
        };
        let authors = hit.authors.iter().map(|author| &*author.name).collect::<Vec<_>>().join(", ");
        let categories = hit
            .categories
            .iter()
            .filter(|category| !category.is_class)
            .map(|category| &*category.name)
            .collect::<Vec<_>>()
            .join(" · ");
        let (data, project) = (self.data.clone(), hit.clone());

        let content = h_flex()
            .size_full()
            .px(px(12.0))
            .gap(token_px("space-3", 12.0, cx))
            .child(image.size_16().flex_none())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(SharedString::new(hit.name.clone())),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(200.0))
                                    .truncate()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(SharedString::from(t::instance::content::by(&authors))),
                            ),
                    )
                    .child(div().truncate().child(SharedString::new(hit.summary.clone())))
                    .child(div().truncate().text_sm().text_color(muted).child(SharedString::from(categories))),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .gap_2()
                    .child(div().text_sm().text_color(muted).child(format_downloads(hit.download_count)))
                    .child(
                        PxButton::new(("install-bedrock", index))
                            .icon(PandoraIcon::Download)
                            .label(t::instance::content::install::label())
                            .on_click(move |_, window, cx| {
                                crate::modals::bedrock_install::open(project.clone(), &data, window, cx)
                            }),
                    ),
            );
        Frame::new(colors).large().render(format!("bedrock-hit-{index}"), content, cx).size_full()
    }
}

impl Page for BedrockBrowsePage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        false
    }
}

fn class_name(class: CurseforgeBedrockClassId) -> &'static str {
    match class {
        CurseforgeBedrockClassId::Addons => t::bedrock::find_addons(),
        CurseforgeBedrockClassId::TexturePacks => t::bedrock::find_textures(),
        CurseforgeBedrockClassId::Skins => t::bedrock::find_skins(),
        CurseforgeBedrockClassId::Maps => t::bedrock::find_maps(),
        CurseforgeBedrockClassId::Scripts => t::bedrock::find_scripts(),
    }
}

fn category_names(class: CurseforgeBedrockClassId) -> SearchableVec<SharedString> {
    let names = categories(class).iter().map(|(name, _)| SharedString::new_static(name));
    SearchableVec::new(std::iter::once(t::bedrock::all_categories().into()).chain(names).collect::<Vec<_>>())
}

/// The names as on CurseForge.
fn categories(class: CurseforgeBedrockClassId) -> &'static [(&'static str, u32)] {
    match class {
        CurseforgeBedrockClassId::Addons => &[
            ("Armor, Tools, and Weapons", 8834),
            ("Cosmetics", 8825),
            ("Data Packs", 4992),
            ("Fantasy", 8828),
            ("Food", 8836),
            ("Horror", 8833),
            ("Magic", 8829),
            ("Maps", 4986),
            ("Miscellaneous", 4996),
            ("Mobs", 4991),
            ("Multiplayer", 8835),
            ("Performance", 8837),
            ("Players", 4990),
            ("PvP", 4993),
            ("Realistic", 4994),
            ("Roleplay", 8827),
            ("Simplistic", 4995),
            ("Skins", 4989),
            ("Survival", 8831),
            ("Technology", 8826),
            ("Texture Packs", 4987),
            ("Themed", 4997),
            ("Utility", 8832),
            ("Vanilla+", 8830),
        ],
        CurseforgeBedrockClassId::TexturePacks => &[
            ("3D Packs", 11330),
            ("Enhanced Visuals", 11332),
            ("GUI", 10747),
            ("Miscellaneous", 6930),
            ("Performance", 11333),
            ("PvP", 6931),
            ("Realistic", 6932),
            ("Shaders", 6939),
            ("Simplistic", 6933),
            ("Themed", 6934),
            ("Utility", 11331),
            ("x16", 6935),
            ("x32", 6936),
            ("x64", 6937),
            ("x128", 6938),
        ],
        CurseforgeBedrockClassId::Skins => &[("Mobs", 6926), ("Players", 6927), ("Skin Packs", 6928)],
        CurseforgeBedrockClassId::Maps => &[
            ("Adventure", 6914),
            ("Creation", 6915),
            ("CTM", 6916),
            ("Custom Terrain", 6917),
            ("Minigame", 6918),
            ("Parkour", 6919),
            ("Puzzle", 6920),
            ("PvP", 6921),
            ("Redstone", 6922),
            ("Rollercoaster", 6923),
            ("Survival", 6924),
        ],
        CurseforgeBedrockClassId::Scripts => &[("Scripts", 6941), ("Utility", 8824)],
    }
}

impl Render for BedrockBrowsePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let page = cx.entity();
        let classes = CurseforgeBedrockClassId::iter()
            .fold(PxSegmented::new("bedrock-class"), |this, class| this.item(class_name(class), None))
            .selected(CurseforgeBedrockClassId::iter().position(|class| class == self.class).unwrap_or(0))
            .on_select({
                let page = page.clone();
                move |index, window, cx| {
                    page.update(cx, |page, cx| {
                        page.set_class(CurseforgeBedrockClassId::iter().nth(index).unwrap_or_default(), window, cx);
                    })
                }
            });
        let sorts = SORTS
            .into_iter()
            .fold(PxSegmented::new("bedrock-sort"), |this, sort| {
                this.item(t::curseforge::sort::get(sort.as_str()).unwrap_or_default(), None)
            })
            .selected(SORTS.iter().position(|sort| *sort == self.sort).unwrap_or(0))
            .on_select(move |index, _, cx| {
                page.update(cx, |page, cx| {
                    if page.sort != SORTS[index] {
                        page.sort = SORTS[index];
                        page.reload(cx);
                    }
                })
            });

        let can_load_more = self.loading.is_some() || self.error.is_some() || self.total > self.hits.len() as u64;
        let count = self.hits.len() + usize::from(can_load_more);
        let results = if count == 0 {
            div().flex_1().text_color(muted).child(t::bedrock::nothing_found()).into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .image_cache(self.images.clone())
                .child(
                    uniform_list("bedrock-hits", count, cx.processor(Self::render_rows))
                        .size_full()
                        .track_scroll(&self.scroll),
                )
                .child(div().w_3().h_full().child(Scrollbar::vertical(&self.scroll)))
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .p(token_px("space-4", 16.0, cx))
            .gap(token_px("space-3", 12.0, cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Input::new(&self.search).prefix(Icon::new(PandoraIcon::Search)).flex_1().pixel_field(cx))
                    .child(
                        Select::new(&self.categories)
                            .search_placeholder(t::common::search())
                            .w(px(220.0))
                            .flex_none()
                            .pixel_field(cx),
                    ),
            )
            .child(h_flex().w_full().flex_wrap().justify_between().gap_2().child(classes).child(sorts))
            .child(results)
    }
}
