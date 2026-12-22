//! Minecraft Bedrock Edition: starting it, and its add-ons.

use std::path::Path;

use bridge::{bedrock::{Bedrock, BedrockGame, BedrockPack, BedrockPackKind}, message::MessageToBackend};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme as _, Icon, WindowExt, h_flex, notification::NotificationType, v_flex};

use crate::{
    component::{pixel::{Frame, FrameColors, display_font, is_pixel, token_color, token_px}, pixel_button::PxButton},
    entity::DataEntities,
    icon::PandoraIcon,
    modals::world::format_size,
    pages::page::Page,
    png_render_cache,
    ui::PageType,
};

/// Starts Minecraft for Windows.
const PLAY: &str = "minecraft://";
const GET_WINDOWS: &str = "https://apps.microsoft.com/detail/9NBLGGH2JHXJ";
const GET_BLOCKINTOSH: &str = "https://www.blockintosh.org/";

pub struct BedrockPage {
    data: DataEntities,
    /// `None` while looking for it.
    bedrock: Option<Bedrock>,
    busy: bool,
}

impl BedrockPage {
    pub fn new(data: &DataEntities, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = Self { data: data.clone(), bedrock: None, busy: false };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (channel, bedrock) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::LoadBedrock { channel });
        cx.spawn(async move |page, cx| {
            let Ok(bedrock) = bedrock.await else { return };
            _ = page.update(cx, |page, cx| {
                page.bedrock = Some(bedrock);
                page.busy = false;
                cx.notify();
            });
        }).detach();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(files))) = picked.await else { return };
            let Ok(Some(added)) = page.update_in(cx, |page, window, cx| {
                if let Some(BedrockGame::Blockintosh { app }) = page.bedrock.as_ref().map(|bedrock| &bedrock.game) {
                    for file in &files {
                        show_error(open::with_detached(file, app.to_string_lossy()), window, cx);
                    }
                    return None;
                }
                page.busy = true;
                cx.notify();
                let (channel, added) = tokio::sync::oneshot::channel();
                page.data.backend_handle.send(MessageToBackend::AddBedrockPacks { files, channel });
                Some(added)
            }) else { return };
            let Ok(added) = added.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match added {
                    Ok(count) => window.push_notification((NotificationType::Success, SharedString::from(t::bedrock::added(count))), cx),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.load(cx);
            });
        }).detach();
    }

    fn delete(&mut self, pack: &BedrockPack, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let (channel, deleted) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::DeleteBedrockPack { path: pack.path.clone(), channel });
        let name = pack.name.clone();
        cx.spawn_in(window, async move |page, cx| {
            let Ok(deleted) = deleted.await else { return };
            _ = page.update_in(cx, |page, window, cx| {
                match deleted {
                    Ok(()) => window.push_notification((NotificationType::Info, SharedString::from(t::bedrock::deleted(&name))), cx),
                    Err(err) => window.push_notification((NotificationType::Error, SharedString::from(err)), cx),
                }
                page.load(cx);
            });
        }).detach();
    }

    fn find_button(&self) -> PxButton {
        PxButton::new("find-packs").icon(PandoraIcon::Search).label(t::bedrock::find())
            .on_click(|_, window, cx| crate::root::switch_page(PageType::BedrockBrowse, &[PageType::Library, PageType::Bedrock], window, cx))
    }

    fn add_button(&self, cx: &mut Context<Self>) -> PxButton {
        PxButton::new("add-pack").icon(PandoraIcon::Plus).label(t::bedrock::add()).disabled(self.busy)
            .on_click(cx.listener(|page, _, window, cx| page.add(window, cx)))
    }

    fn render_pack(&self, index: usize, pack: &BedrockPack, is_last: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let border = token_color("border", cx).unwrap_or(theme.border);
        let art_bg = token_color("bg-active", cx).unwrap_or(theme.muted);
        let border_width = px(crate::theme_file::ThemeExtras::get(cx).border_width);
        let art = match pack.icon.clone() {
            Some(icon) => png_render_cache::render_with_transform(icon, png_render_cache::ImageTransformation::Resize { width: 32, height: 32 }, cx).size(px(32.0)).into_any_element(),
            None => Icon::new(PandoraIcon::Box).size(if is_pixel(cx) { px(24.0) } else { px(16.0) }).into_any_element(),
        };
        let kind = match pack.kind {
            BedrockPackKind::Behavior => t::bedrock::behavior(),
            BedrockPackKind::Resources => t::bedrock::resources(),
            BedrockPackKind::Skins => t::bedrock::skins(),
        };
        let deleted = pack.clone();
        h_flex().w_full().gap(token_px("space-3", 12.0, cx)).px(px(14.0)).py(px(10.0))
            .when(!is_last, |this| this.border_b(border_width).border_color(border))
            .child(div().size(px(32.0)).flex_none().flex().items_center().justify_center().bg(art_bg).text_color(muted).child(art))
            .child(v_flex().flex_1().min_w_0()
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(pack.name.clone())))
                .child(div().truncate().text_sm().text_color(muted).child(format!("{kind} · {} · {}", pack.version, format_size(pack.size)))))
            .child(PxButton::new(("delete-pack", index)).ghost().icon(PandoraIcon::Trash2).disabled(self.busy)
                .on_click(cx.listener(move |page, _, window, cx| page.delete(&deleted, window, cx))))
    }
}

fn show_error(result: std::io::Result<()>, window: &mut Window, cx: &mut App) {
    if let Err(err) = result {
        window.push_notification((NotificationType::Error, SharedString::from(t::bedrock::error(&err.to_string()))), cx);
    }
}

impl Page for BedrockPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        true
    }
}

impl Render for BedrockPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = token_color("text-muted", cx).unwrap_or(theme.muted_foreground);
        let colors = FrameColors {
            fill: Some(token_color("bg-elevated", cx).unwrap_or(theme.background)),
            border: Some(token_color("border", cx).unwrap_or(theme.border)),
            bevel_top: token_color("bevel-light", cx),
            bevel_bottom: None,
        };
        let content = v_flex().p(token_px("space-6", 32.0, cx)).gap(token_px("space-4", 16.0, cx)).max_w(px(720.0))
            .child(div().font_family(display_font(cx)).text_size(px(26.0)).line_height(px(30.0)).font_weight(FontWeight::SEMIBOLD).child(t::bedrock::title()));
        let Some(bedrock) = &self.bedrock else { return content };
        let about = |text: &'static str| div().text_color(muted).child(text);
        let play = |open: Box<dyn Fn(&mut Window, &mut App)>| PxButton::new("play-bedrock").primary().icon(PandoraIcon::Play).label(t::shell::play())
            .on_click(move |_, window, cx| open(window, cx));

        match &bedrock.game {
            BedrockGame::Unavailable => content.child(about(t::bedrock::unavailable())),
            BedrockGame::Missing => {
                let (text, label, url) = if cfg!(target_os = "macos") {
                    (t::bedrock::blockintosh_missing(), t::bedrock::get_blockintosh(), GET_BLOCKINTOSH)
                } else {
                    (t::bedrock::windows_missing(), t::bedrock::get_windows(), GET_WINDOWS)
                };
                content.child(about(text)).child(h_flex().child(PxButton::new("get-bedrock").primary().icon(PandoraIcon::ExternalLink).label(label)
                    .on_click(move |_, _, cx| cx.open_url(url))))
            },
            BedrockGame::Blockintosh { app } => {
                let app = app.clone();
                content.child(about(t::bedrock::blockintosh())).child(h_flex().gap_2()
                    .child(play(Box::new(move |window, cx| show_error(open::that_detached(&app), window, cx))))
                    .child(self.find_button())
                    .child(self.add_button(cx)))
            },
            BedrockGame::Windows { folder } => {
                let folder = folder.clone();
                let packs = &bedrock.packs;
                let rows = packs.iter().enumerate().fold(v_flex(), |rows, (index, pack)| rows.child(self.render_pack(index, pack, index + 1 == packs.len(), cx)));
                content.child(about(t::bedrock::windows()))
                    .child(h_flex().gap_2()
                        .child(play(Box::new(|window, cx| show_error(open::that_detached(PLAY), window, cx))))
                        .child(self.find_button())
                    .child(self.add_button(cx))
                        .child(PxButton::new("bedrock-folder").ghost().icon(PandoraIcon::FolderOpen).label(t::bedrock::open_folder())
                            .on_click(move |_, window, cx| crate::open_folder(Path::new(&folder), window, cx))))
                    .child(if packs.is_empty() { about(t::bedrock::none()).into_any_element() } else { Frame::new(colors).large().render("bedrock-packs", rows, cx).into_any_element() })
            },
        }
    }
}
