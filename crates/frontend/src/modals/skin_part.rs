//! Making skin parts out of a skin or of a layer, and giving them another name.

use std::sync::Arc;

use bridge::skin_parts::SkinPartChange;
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Selectable, WindowExt,
    button::Button,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement,
    v_flex,
};
use image::RgbaImage;
use schema::{minecraft_profile::SkinVariant, unique_bytes::UniqueBytes};

use crate::{
    component::{
        pixel::token_color,
        pixel_button::{PixelButton as _, PxButton, PxButtonKind},
        pixel_dialog::PixelDialog,
        pixel_field::PixelField,
    },
    entity::DataEntities,
    labelled,
    pages::skin_editor_page::{SkinEditorPage, part_picture},
    skin_editor::{
        document::Selection,
        texture::{self, Piece},
    },
    skin_renderer::{determine_skin_variant, edit::Layout},
    skin_thumbnail_cache::SkinThumbnailCache,
};

const WIDTH: Pixels = px(180.0);
const HEIGHT: Pixels = px(200.0);

/// What a part is cut out of.
pub struct Source {
    pub image: RgbaImage,
    pub slim: bool,
    pub selection: Option<Selection>,
}

struct NewPart {
    page: WeakEntity<SkinEditorPage>,
    /// The skins to choose from while there's no source.
    data: Option<DataEntities>,
    thumbnails: Entity<SkinThumbnailCache>,
    source: Option<Source>,
    /// The pieces the source has, and whether they are in the part.
    pieces: Vec<(Piece, bool)>,
    picture: Option<Arc<RenderImage>>,
    name: Entity<InputState>,
}

/// Takes a part from another skin. With `None` one from the library can be chosen.
pub fn open_from_skin(
    skin: Option<UniqueBytes>,
    data: DataEntities,
    page: WeakEntity<SkinEditorPage>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = t::skin_editor::parts::from_skin_title();
    open(
        title,
        t::skin_editor::parts::new_name().into(),
        Some(data),
        page,
        window,
        cx,
        |view, window, cx| {
            if let Some(skin) = skin {
                view.choose_skin(&skin, window, cx);
            }
        },
    );
}

pub fn open_from_layer(
    source: Source,
    name: Arc<str>,
    page: WeakEntity<SkinEditorPage>,
    window: &mut Window,
    cx: &mut App,
) {
    open(t::skin_editor::parts::save(), name.into(), None, page, window, cx, |view, window, cx| {
        view.set_source(source, window, cx)
    });
}

fn open(
    title: &'static str,
    name: SharedString,
    data: Option<DataEntities>,
    page: WeakEntity<SkinEditorPage>,
    window: &mut Window,
    cx: &mut App,
    start: impl FnOnce(&mut NewPart, &mut Window, &mut Context<NewPart>),
) {
    let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
    let view = cx.new(|cx| {
        cx.on_release(|view: &mut NewPart, cx| view.set_picture(None, cx)).detach();
        let mut view = NewPart {
            page,
            data,
            thumbnails: SkinThumbnailCache::new(cx),
            source: None,
            pieces: Vec::new(),
            picture: None,
            name: name.clone(),
        };
        start(&mut view, window, cx);
        view
    });
    let field = name.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let keep = view.clone();
        dialog
            .w(px(520.0))
            .pixel_title(title, cx)
            .submit_on_enter(&name, move |window, cx| keep.update(cx, |view, cx| view.keep(window, cx)))
            .child(view.clone())
    });
    field.update(cx, |input, cx| input.focus(window, cx));
}

impl NewPart {
    fn choose_skin(&mut self, skin: &UniqueBytes, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = texture::read(skin) else { return };
        let slim = determine_skin_variant(skin).is_some_and(texture::is_slim);
        self.set_source(
            Source {
                image,
                slim,
                selection: None,
            },
            window,
            cx,
        );
    }

    fn set_source(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let everything =
            texture::cut_out(&source.image, &Layout::new(source.slim), &Piece::ALL, source.selection.as_deref());
        let pieces = Piece::in_image(&everything, &Layout::new(source.slim));
        // From a whole skin mostly something of the outer layer is wanted, like a hat.
        let is_whole = texture::is_whole_skin(&everything);
        let first = if pieces.contains(&Piece::Hat) {
            Piece::Hat
        } else {
            Piece::Head
        };
        self.pieces = pieces.into_iter().map(|piece| (piece, !is_whole || piece == first)).collect();
        self.source = Some(source);
        self.changed(window, cx);
    }

    fn part(&self) -> Option<RgbaImage> {
        let source = self.source.as_ref()?;
        let pieces: Vec<_> = self.pieces.iter().filter(|(_, chosen)| *chosen).map(|(piece, _)| *piece).collect();
        let part = texture::cut_out(&source.image, &Layout::new(source.slim), &pieces, source.selection.as_deref());
        (!texture::is_empty(&part)).then_some(part)
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slim = self.source.as_ref().is_some_and(|source| source.slim);
        let part = self.part().unwrap_or_else(texture::empty);
        self.set_picture(Some(part_picture(&part, slim, WIDTH, HEIGHT, window.scale_factor())), cx);
        cx.notify();
    }

    fn set_picture(&mut self, picture: Option<Arc<RenderImage>>, cx: &mut App) {
        if let Some(old) = std::mem::replace(&mut self.picture, picture) {
            cx.drop_image(old, None);
        }
    }

    fn name(&self, cx: &App) -> Arc<str> {
        let name = self.name.read(cx).value();
        if name.trim().is_empty() {
            t::skin_editor::parts::new_name().into()
        } else {
            name.trim().into()
        }
    }

    /// Adds it to the user's skin parts.
    fn keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(part), Some(source)) = (self.part(), &self.source) else {
            return;
        };
        let part = if source.slim {
            texture::convert_arms(&part, false)
        } else {
            part
        };
        let change = SkinPartChange::Add {
            name: self.name(cx),
            png: texture::write(&part).into(),
        };
        _ = self.page.update(cx, |page, cx| page.change_parts(Some(change), cx));
        window.close_dialog(cx);
    }

    fn add_to_skin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(part), Some(source)) = (self.part(), &self.source) else {
            return;
        };
        let (name, slim) = (self.name(cx), source.slim);
        _ = self.page.update(cx, |page, cx| page.add_part(name, &part, slim, cx));
        window.close_dialog(cx);
    }

    fn render_skins(&self, data: &DataEntities, cx: &mut Context<Self>) -> Div {
        let skins = data.use_skin_library(cx).map(|library| library.skins.clone());
        let theme = cx.theme();
        let hover = token_color("bg-hover", cx).unwrap_or(theme.list_hover);
        let muted = theme.muted_foreground;
        let Some(skins) = skins.filter(|skins| !skins.is_empty()) else {
            return div().text_color(muted).child(t::skin_editor::parts::no_skins());
        };
        let skins: Vec<_> = skins
            .iter()
            .rev()
            .enumerate()
            .map(|(index, skin)| {
                let variant = determine_skin_variant(skin).unwrap_or(SkinVariant::Classic);
                let picture = self.thumbnails.update(cx, |thumbnails, cx| thumbnails.get_or_queue(skin, variant, cx));
                let skin = skin.clone();
                div()
                    .id(("choose-skin", index))
                    .size(px(104.0))
                    .p_1()
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .children(picture.map(|picture| img(picture).size_full()))
                    .on_click(cx.listener(move |view, _, window, cx| view.choose_skin(&skin, window, cx)))
            })
            .collect();
        v_flex().gap_3().child(t::skin_editor::parts::choose_skin()).child(
            div().h(px(300.0)).child(
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(h_flex().flex_wrap().gap_1().children(skins)),
            ),
        )
    }
}

impl Render for NewPart {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Its thumbnails arrive one by one.
        if self.source.is_none()
            && let Some(data) = self.data.clone()
        {
            return self.render_skins(&data, cx);
        }
        let pieces =
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(self.pieces.iter().enumerate().map(|(index, (piece, chosen))| {
                    let label = match piece {
                        Piece::Hat => t::skin_editor::piece::hat(),
                        Piece::Head => t::skin_editor::piece::head(),
                        Piece::Jacket => t::skin_editor::piece::jacket(),
                        Piece::Body => t::skin_editor::piece::body(),
                        Piece::Sleeves => t::skin_editor::piece::sleeves(),
                        Piece::Arms => t::skin_editor::piece::arms(),
                        Piece::Trousers => t::skin_editor::piece::trousers(),
                        Piece::Legs => t::skin_editor::piece::legs(),
                    };
                    Button::new(("piece", index))
                        .label(label)
                        .selected(*chosen)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.pieces[index].1 ^= true;
                            view.changed(window, cx);
                        }))
                        .pixel(PxButtonKind::Secondary)
                }));
        let nothing = self.pieces.iter().all(|(_, chosen)| !chosen);
        let from_skin = self.data.is_some();
        let keep = PxButton::new("keep-part")
            .label(t::skin_editor::parts::keep())
            .disabled(nothing)
            .on_click(cx.listener(|view, _, window, cx| view.keep(window, cx)));
        let buttons = h_flex().justify_end().gap_2().child(if from_skin { keep } else { keep.primary() }).when(
            from_skin,
            |this| {
                this.child(
                    PxButton::new("add-part")
                        .primary()
                        .label(t::skin_editor::parts::add())
                        .disabled(nothing)
                        .on_click(cx.listener(|view, _, window, cx| view.add_to_skin(window, cx))),
                )
            },
        );
        v_flex()
            .w_full()
            .gap_4()
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_4()
                    .children(self.picture.clone().map(|picture| img(picture).w(WIDTH).h(HEIGHT).flex_none()))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_4()
                            .child(labelled(t::skin_editor::parts::name(), Input::new(&self.name).pixel_field(cx)))
                            .child(if self.pieces.is_empty() {
                                div().text_color(cx.theme().muted_foreground).child(t::skin_editor::parts::nothing())
                            } else {
                                labelled(t::skin_editor::parts::pieces(), pieces)
                            }),
                    ),
            )
            .child(buttons)
    }
}

pub fn open_rename(name: Arc<str>, page: WeakEntity<SkinEditorPage>, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(name.to_string()));
    let field = input.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let rename = {
            let (input, name, page) = (input.clone(), name.clone(), page.clone());
            move |window: &mut Window, cx: &mut App| {
                let to: Arc<str> = input.read(cx).value().trim().into();
                if !to.is_empty() && to != name {
                    _ = page.update(cx, |page, cx| {
                        page.change_parts(Some(SkinPartChange::Rename { from: name.clone(), to }), cx)
                    });
                }
                window.close_dialog(cx);
            }
        };
        dialog
            .pixel_title(t::skin_editor::parts::rename_title(), cx)
            .submit_on_enter(&input, rename.clone())
            .child(
                v_flex().gap_4().child(Input::new(&input).pixel_field(cx)).child(
                    h_flex().justify_end().child(
                        PxButton::new("rename-part")
                            .primary()
                            .label(t::skin_editor::parts::rename())
                            .on_click(move |_, window, cx| rename(window, cx)),
                    ),
                ),
            )
    });
    // Opening the dialog moves the focus to it, so this comes after.
    field.update(cx, |input, cx| input.focus(window, cx));
}
