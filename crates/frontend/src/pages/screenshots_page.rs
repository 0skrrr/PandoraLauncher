//! The screenshots of every instance, newest first.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use bridge::instance::InstanceID;
use chrono::{DateTime, Local};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _,
    button::Button,
    h_flex,
    menu::{DropdownMenu, PopupMenuItem},
    scroll::Scrollbar,
    v_flex,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    component::pixel::{Frame, FrameColors, keyboard_focus, token_color},
    component::pixel_button::{PixelButton, PxButtonKind},
    entity::{DataEntities, instance::InstanceAddedEvent},
    icon::PandoraIcon,
    modals,
    pages::page::Page,
};

const GAP: Pixels = px(12.0);
const MIN_WIDTH: Pixels = px(220.0);
/// The scrollbar is drawn over the right side of the list.
const SCROLLBAR_WIDTH: Pixels = px(20.0);
const CAPTION_HEIGHT: Pixels = px(44.0);
/// How wide pictures in the grid are, in real pixels.
const THUMBNAIL_WIDTH: u32 = 512;
/// How many pictures that aren't on screen stay in memory.
const KEEP_THUMBNAILS: usize = 100;
/// How many files are read at the same time.
const LOAD_AT_ONCE: usize = 4;

#[derive(Clone)]
pub struct Screenshot {
    pub path: Arc<Path>,
    pub filename: Arc<str>,
    pub instance: InstanceID,
    /// `None` if instances share their screenshots folder.
    pub instance_name: Option<SharedString>,
    taken: SystemTime,
}

impl Screenshot {
    pub fn instance_name(&self) -> SharedString {
        self.instance_name.clone().unwrap_or_else(|| t::screenshots::shared().into())
    }

    pub fn date(&self) -> SharedString {
        DateTime::<Local>::from(self.taken).format("%d/%m/%Y %H:%M").to_string().into()
    }
}

/// Finds the screenshots in the `.minecraft` folders of these instances.
fn find(instances: Vec<(InstanceID, SharedString, Arc<Path>)>) -> Vec<Screenshot> {
    let mut folders: Vec<(PathBuf, InstanceID, Option<SharedString>)> = Vec::new();
    for (id, name, dot_minecraft) in instances {
        let Ok(folder) = dot_minecraft.join("screenshots").canonicalize() else {
            continue;
        };
        match folders.iter_mut().find(|(other, ..)| *other == folder) {
            Some((_, _, shared)) => *shared = None,
            None => folders.push((folder, id, Some(name))),
        }
    }
    let mut screenshots = Vec::new();
    for (folder, instance, instance_name) in folders {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let (Ok(filename), Ok(metadata)) = (entry.file_name().into_string(), entry.metadata()) else {
                continue;
            };
            if !metadata.is_file() || path.extension().is_none_or(|extension| extension != "png") {
                continue;
            }
            screenshots.push(Screenshot {
                path: path.into(),
                filename: filename.into(),
                instance,
                instance_name: instance_name.clone(),
                taken: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
    }
    screenshots.sort_by(|a, b| b.taken.cmp(&a.taken).then_with(|| b.filename.cmp(&a.filename)));
    screenshots
}

/// Reads a picture and makes it at most this big.
pub fn load_image(path: &Path, max_size: u32) -> image::ImageResult<Arc<RenderImage>> {
    let mut image = image::open(path)?;
    if image.width() > max_size || image.height() > max_size {
        image = image.thumbnail(max_size, max_size);
    }
    let mut data = image.into_rgba8();
    // GPUI wants BGRA.
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(data)])))
}

pub struct ScreenshotsPage {
    data: DataEntities,
    /// `None` while looking for them.
    all: Option<Vec<Screenshot>>,
    find_task: Task<()>,
    /// The ones of the chosen instance.
    shown: Vec<Screenshot>,
    /// Shows only the screenshots with this [`Screenshot::instance_name`].
    only: Option<SharedString>,
    /// `None` if the picture can't be read.
    thumbnails: FxHashMap<Arc<Path>, Option<Arc<RenderImage>>>,
    loading: bool,
    /// Which of `shown` are on screen.
    visible: Range<usize>,
    /// Room for a row of screenshots.
    width: Pixels,
    scroll_handle: UniformListScrollHandle,
}

impl ScreenshotsPage {
    pub fn new(data: &DataEntities, _: &mut Window, cx: &mut Context<Self>) -> Self {
        // While Pandora starts, instances are still being loaded.
        cx.subscribe(&data.instances, |page, _, _: &InstanceAddedEvent, cx| page.find(cx))
            .detach();
        cx.on_release(|page, cx| {
            for image in page.thumbnails.drain().filter_map(|(_, image)| image) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut page = Self {
            data: data.clone(),
            all: None,
            find_task: Task::ready(()),
            shown: Vec::new(),
            only: None,
            thumbnails: FxHashMap::default(),
            loading: false,
            visible: 0..0,
            width: px(0.0),
            scroll_handle: UniformListScrollHandle::new(),
        };
        page.find(cx);
        page
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let instances: Vec<_> = self
            .data
            .instances
            .read(cx)
            .entries
            .values()
            .map(|instance| {
                let instance = instance.read(cx);
                (instance.id, instance.name.clone(), instance.dot_minecraft_folder.clone())
            })
            .collect();
        let found = cx.background_spawn(async move { find(instances) });
        self.find_task = cx.spawn(async move |page, cx| {
            let found = found.await;
            _ = page.update(cx, |page, cx| {
                page.all = Some(found);
                page.filter(page.only.clone(), cx);
            });
        });
    }

    fn filter(&mut self, only: Option<SharedString>, cx: &mut Context<Self>) {
        self.shown = self
            .all
            .iter()
            .flatten()
            .filter(|shot| only.is_none() || only == Some(shot.instance_name()))
            .cloned()
            .collect();
        self.only = only;
        cx.notify();
    }

    /// Takes a deleted screenshot out of the page.
    pub fn remove(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.all.iter_mut().for_each(|all| all.retain(|shot| &*shot.path != path));
        let only = self
            .only
            .take()
            .filter(|only| self.all.iter().flatten().any(|shot| shot.instance_name() == *only));
        self.filter(only, cx);
    }

    fn columns(&self) -> usize {
        (((self.width + GAP) / (MIN_WIDTH + GAP)) as usize).max(1)
    }

    /// Loads the pictures that are on screen, a few at a time, so it follows the scrolling.
    fn load_thumbnails(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let visible = self.shown.get(self.visible.clone()).unwrap_or_default();
        let paths: Vec<_> = visible
            .iter()
            .map(|shot| shot.path.clone())
            .filter(|path| !self.thumbnails.contains_key(path))
            .take(LOAD_AT_ONCE)
            .collect();
        if paths.is_empty() {
            return;
        }
        if self.thumbnails.len() > KEEP_THUMBNAILS + visible.len() {
            let visible: FxHashSet<_> = visible.iter().map(|shot| shot.path.clone()).collect();
            let gone = self
                .thumbnails
                .extract_if(|path, _| !visible.contains(path))
                .filter_map(|(_, image)| image)
                .collect::<Vec<_>>();
            gone.into_iter().for_each(|image| cx.drop_image(image, Some(window)));
        }
        self.loading = true;
        let images = futures::future::join_all(paths.into_iter().map(|path| {
            cx.background_spawn(async move {
                let image = load_image(&path, THUMBNAIL_WIDTH)
                    .inspect_err(|err| log::warn!("Can't show {}: {err}", path.display()))
                    .ok();
                (path, image)
            })
        }));
        cx.spawn(async move |page, cx| {
            let images = images.await;
            _ = page.update(cx, |page, cx| {
                page.thumbnails.extend(images);
                page.loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn render_rows(&mut self, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let columns = self.columns();
        self.visible = rows.start * columns..(rows.end * columns).min(self.shown.len());
        self.load_thumbnails(window, cx);

        let width = (self.width - GAP * (columns - 1) as f32) / columns as f32;
        rows.map(|row| {
            h_flex().items_start().gap(GAP).pb(GAP).children(
                (row * columns..(row + 1) * columns)
                    .filter_map(|index| self.render_screenshot(index, width, window, cx)),
            )
        })
        .collect()
    }

    fn render_screenshot(
        &self,
        index: usize,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let shot = self.shown.get(index)?;
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let hover = token_color("border-strong", cx).unwrap_or(theme.muted_foreground);
        let fill = token_color("bg-elevated", cx).unwrap_or(theme.background);
        let height = width * (9.0 / 16.0);

        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        // Inside the border of the frame, and the space next to it.
        let radius = (theme.radius - border_width * 2.0).max(px(0.0));

        let picture = div()
            .w_full()
            .h(height)
            .flex()
            .items_center()
            .justify_center()
            .text_color(muted)
            .map(|this| match self.thumbnails.get(&shot.path) {
                Some(Some(image)) => {
                    this.child(img(image.clone()).size_full().rounded(radius).object_fit(ObjectFit::Cover))
                },
                Some(None) => this.child(t::screenshots::unreadable()),
                None => this,
            });
        let id = ElementId::from(("screenshot", index));
        let group: SharedString = format!("screenshot-{index}").into();
        let colors = |border| FrameColors {
            fill: Some(fill),
            border: Some(border),
            ..Default::default()
        };
        let frame = Frame::new(colors(border)).hover(colors(hover)).render(
            group.clone(),
            div().w_full().p(border_width).child(picture),
            cx,
        );
        let caption = h_flex()
            .w_full()
            .h(CAPTION_HEIGHT - GAP)
            .gap_2()
            .text_sm()
            .child(div().flex_1().min_w_0().truncate().child(shot.instance_name()))
            .child(div().flex_none().text_color(muted).child(shot.date()));

        let cell = div()
            .id(id.clone())
            .group(group)
            .w(width)
            .flex_none()
            .cursor_pointer()
            .child(frame)
            .child(caption)
            .on_click(cx.listener(move |page, _, window, cx| {
                modals::screenshot::open(
                    page.shown.clone(),
                    index,
                    cx.weak_entity(),
                    page.data.backend_handle.clone(),
                    window,
                    cx,
                );
            }));
        Some(keyboard_focus(cell, id, window, cx))
    }

    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut names: Vec<_> = self.all.iter().flatten().map(|shot| shot.instance_name()).collect();
        names.sort();
        names.dedup();
        let page = cx.entity();
        Button::new("screenshots-of")
            .label(self.only.clone().unwrap_or_else(|| t::screenshots::all_instances().into()))
            .icon(PandoraIcon::ChevronDown)
            .pixel(PxButtonKind::Secondary)
            .dropdown_menu(move |menu, window, _| {
                let item = |label: SharedString, only: Option<SharedString>| {
                    PopupMenuItem::new(label)
                        .on_click(window.listener_for(&page, move |page, _, _, cx| page.filter(only.clone(), cx)))
                };
                let menu = menu.item(item(t::screenshots::all_instances().into(), None));
                names.iter().fold(menu, |menu, name| menu.item(item(name.clone(), Some(name.clone()))))
            })
    }
}

impl Page for ScreenshotsPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        false
    }
}

impl Render for ScreenshotsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let Some(all) = &self.all else {
            return v_flex().size_full().p_6().text_color(muted).child(t::screenshots::looking());
        };
        if all.is_empty() {
            return v_flex().size_full().p_6().text_color(muted).child(t::screenshots::none());
        }

        let page = cx.weak_entity();
        let measure = canvas(
            move |bounds, _, cx| {
                _ = page.update(cx, |page, cx| {
                    let width = bounds.size.width - SCROLLBAR_WIDTH;
                    if page.width != width {
                        page.width = width;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let rows = self.shown.len().div_ceil(self.columns());
        v_flex()
            .size_full()
            .p_6()
            .pr_2()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(self.render_filter(cx))
                    .child(div().text_color(muted).child(t::screenshots::count(self.shown.len()))),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(measure)
                    .when(self.width > px(0.0), |this| {
                        this.child(
                            uniform_list("screenshots", rows, cx.processor(Self::render_rows))
                                .size_full()
                                .track_scroll(&self.scroll_handle),
                        )
                    })
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{InstanceID, find};

    #[test]
    fn finds_pictures_once() {
        let root = std::env::temp_dir().join(format!("pandora-screenshots-{}", std::process::id()));
        for (instance, file) in [("a", "1.png"), ("a", "2.png"), ("a", "notes.txt"), ("b", "3.png")] {
            let folder = root.join(instance).join("screenshots");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(file), "").unwrap();
        }
        let instance = |index, name: &'static str, folder: &str| {
            (InstanceID { index, generation: 0 }, name.into(), root.join(folder).into())
        };
        // C uses the same folder as A, and D has no screenshots.
        let found = find(vec![
            instance(0, "A", "a"),
            instance(1, "B", "b"),
            instance(2, "C", "a"),
            instance(3, "D", "d"),
        ]);
        std::fs::remove_dir_all(&root).unwrap();
        let mut found: Vec<_> = found.iter().map(|shot| (&*shot.filename, shot.instance_name.as_deref())).collect();
        found.sort();
        assert_eq!(found, [("1.png", None), ("2.png", None), ("3.png", Some("B"))]);
    }
}
