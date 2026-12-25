//! The skin editor's page: tools on the left, the skin in the middle, and colours, layers and skin parts on the right.
//! What's edited is in `skin_editor`, this only shows it.

use std::sync::Arc;

use bridge::{message::MessageToBackend, skin_parts::SkinPartChange};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Disableable, Selectable, WindowExt,
    button::Button,
    h_flex,
    input::{InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    notification::{Notification, NotificationType},
    scroll::ScrollableElement,
    slider::{SliderEvent, SliderState},
    v_flex,
};
use schema::unique_bytes::UniqueBytes;

use crate::{
    component::{
        pixel::{Frame, FrameColors, is_pixel, token_color},
        pixel_button::{PixelButton as _, PxButton, PxButtonKind},
        pixel_tabs::{PxSegmented, PxTabs},
    },
    entity::DataEntities,
    icon::PandoraIcon,
    pages::page::Page,
    skin_editor::{
        self, Session,
        color::{Adjustment, Color, Hsv, parse_hex, to_hex},
        document::{Brush, Document, Scope, Tool},
        texture::{self, Piece},
    },
    skin_renderer::edit::{Camera, Limb, Surface, Texel, View},
};

mod canvas;
mod panels;

use canvas::{Drag, Picture};
pub use panels::part_picture;
use panels::{ShownPart, shown_parts};

/// Wide enough to be easy to click.
const ICON_BUTTON: Pixels = px(34.0);
const START: Camera = Camera {
    yaw: 25.0,
    pitch: 12.0,
    zoom: 1.0,
    pan: (0.0, 0.0),
};

pub struct SkinEditorPage {
    data: DataEntities,
    session: Entity<Session>,
    focus_handle: FocusHandle,

    tool: Tool,
    /// The one to go back to after picking a colour.
    previous_tool: Tool,
    color: Hsv,
    alpha: u8,
    size: u32,
    mirror: bool,
    shift_hue: bool,
    fill_scope: Scope,
    select_scope: Scope,

    view: View,
    picture: Picture,
    drag: Option<Drag>,
    hover: Option<Texel>,
    /// Space is held to move the camera with any tool.
    moving_camera: bool,

    tab: usize,
    hex: Entity<InputState>,
    /// Where the fields for choosing a colour are.
    color_bounds: [Bounds<Pixels>; 3],
    strength: Entity<SliderState>,
    adjust: [Entity<SliderState>; 3],
    /// The user's skin parts, then the ones that come with Pandora.
    parts: Vec<ShownPart>,
    parts_task: Task<()>,
    save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SkinEditorPage {
    pub fn new(data: &DataEntities, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = skin_editor::session(cx);
        let color = session.read(cx).recent.first().copied().unwrap_or([200, 60, 60, 255]);
        let hex = cx.new(|cx| InputState::new(window, cx).default_value(to_hex(color)));
        let slider = |min: f32, max: f32, value: f32, cx: &mut Context<Self>| {
            cx.new(|_| SliderState::new().min(min).max(max).step(1.0).default_value(value))
        };
        let strength = slider(1.0, 10.0, 4.0, cx);
        let adjust = [
            slider(-180.0, 180.0, 0.0, cx),
            slider(-100.0, 100.0, 0.0, cx),
            slider(-100.0, 100.0, 0.0, cx),
        ];
        let mut subscriptions = vec![
            cx.observe_in(&session, window, |page, _, window, cx| page.session_changed(window, cx)),
            cx.subscribe_in(&hex, window, |page, hex, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(color) = parse_hex(&hex.read(cx).value())
                    && color[..3] != page.rgba()[..3]
                {
                    page.color = Hsv::of(color);
                    cx.notify();
                }
            }),
        ];
        subscriptions.extend(adjust.iter().map(|slider| {
            cx.subscribe(slider, |page: &mut Self, _, _: &SliderEvent, cx| {
                let [hue, saturation, brightness] =
                    page.adjust.each_ref().map(|slider| slider.read(cx).value().start());
                let adjustment = Adjustment {
                    hue,
                    saturation: saturation / 100.0,
                    brightness: brightness / 100.0,
                };
                page.session
                    .update(cx, |session, cx| session.change(cx, |document| document.set_adjustment(adjustment)));
            })
        }));
        let document = &session.read(cx).document;
        // Most of the time the body is painted, but hair and clothes on the outer layer shouldn't be missing at first.
        let has_outer = Piece::in_image(&document.composite(), document.layout()).into_iter().any(Piece::is_outer);
        let surface = if has_outer { Surface::Outer } else { Surface::Body };
        let mut page = Self {
            data: data.clone(),
            session,
            focus_handle: cx.focus_handle(),
            tool: Tool::Pencil,
            previous_tool: Tool::Pencil,
            color: Hsv::of(color),
            alpha: color[3],
            size: 1,
            mirror: false,
            shift_hue: true,
            fill_scope: Scope::Area,
            select_scope: Scope::Brush,
            view: View {
                camera: START,
                surface,
                flat: false,
                spread: false,
                grid: true,
                hidden: 0,
            },
            picture: Picture::default(),
            drag: None,
            hover: None,
            moving_camera: false,
            tab: 0,
            hex,
            color_bounds: Default::default(),
            strength,
            adjust,
            parts: Vec::new(),
            parts_task: Task::ready(()),
            save_task: None,
            _subscriptions: subscriptions,
        };
        page.change_parts(None, cx);
        // For the shortcuts.
        page.focus_handle.focus(window, cx);
        cx.on_release(|page, cx| {
            page.picture.drop_images(cx);
            page.show_parts(Vec::new(), cx);
        })
        .detach();
        page
    }

    fn session_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another step applied the colours, or undo took them back.
        if self.session.read(cx).document.adjustment() == Adjustment::default() {
            for slider in &self.adjust {
                if slider.read(cx).value().start() != 0.0 {
                    slider.update(cx, |slider, cx| slider.set_value(0.0, window, cx));
                }
            }
        }
        cx.notify();
    }

    fn change<R>(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Document) -> R) -> R {
        self.session.update(cx, |session, cx| session.change(cx, change))
    }

    fn rgba(&self) -> Color {
        self.color.color(self.alpha)
    }

    fn brush(&self, cx: &App) -> Brush {
        Brush {
            color: self.rgba(),
            size: self.size,
            mirror: self.mirror,
            strength: self.strength.read(cx).value().start(),
            shift_hue: self.shift_hue,
        }
    }

    /// Uses this colour, and shows it in the text field.
    fn set_color(&mut self, color: Hsv, window: &mut Window, cx: &mut Context<Self>) {
        self.color = color;
        let hex = to_hex(self.rgba());
        self.hex.update(cx, |input, cx| input.set_value(hex, window, cx));
        cx.notify();
    }

    fn choose_color(&mut self, color: Color, window: &mut Window, cx: &mut Context<Self>) {
        self.alpha = color[3];
        let mut hsv = Hsv::of(color);
        if hsv.saturation == 0.0 {
            // Grey has no hue, so the slider can stay.
            hsv.hue = self.color.hue;
        }
        self.set_color(hsv, window, cx);
    }

    fn choose_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        if self.tool != Tool::Picker {
            self.previous_tool = self.tool;
        }
        self.tool = tool;
        cx.notify();
    }

    fn set_surface(&mut self, surface: Surface, cx: &mut Context<Self>) {
        self.view.surface = surface;
        self.hover = None;
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Not while typing a colour.
        if self.hex.focus_handle(cx).is_focused(window) {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if modifiers.secondary() {
            match key {
                "z" if modifiers.shift => self.change(cx, Document::redo),
                "z" => self.change(cx, Document::undo),
                "y" => self.change(cx, Document::redo),
                "a" => self.change(cx, Document::select_all),
                "d" => self.change(cx, Document::clear_selection),
                "s" => self.save(window, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if modifiers.alt || modifiers.control || modifiers.platform {
            return;
        }
        match key {
            "space" => self.moving_camera = true,
            "b" => self.choose_tool(Tool::Pencil, cx),
            "e" => self.choose_tool(Tool::Eraser, cx),
            "t" => self.choose_tool(Tool::AutoTone, cx),
            "g" => self.choose_tool(Tool::Fill, cx),
            "d" => self.choose_tool(Tool::Darken, cx),
            "l" => self.choose_tool(Tool::Lighten, cx),
            "i" => self.choose_tool(Tool::Picker, cx),
            "s" => self.choose_tool(Tool::Select, cx),
            "m" => self.mirror ^= true,
            "h" => self.view.grid ^= true,
            "x" => self.set_surface(
                if self.view.surface == Surface::Outer {
                    Surface::Body
                } else {
                    Surface::Outer
                },
                cx,
            ),
            "1" | "2" | "3" | "4" => self.size = key.parse().unwrap_or(1),
            "left" => self.turn(-45.0, 0.0),
            "right" => self.turn(45.0, 0.0),
            "up" => self.turn(0.0, 15.0),
            "down" => self.turn(0.0, -15.0),
            "0" => self.view.camera = START,
            "delete" | "backspace" => self.change(cx, Document::erase_selected),
            "escape" if self.session.read(cx).document.selection().is_some() => {
                self.change(cx, Document::clear_selection)
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn turn(&mut self, yaw: f64, pitch: f64) {
        let camera = &mut self.view.camera;
        camera.yaw = (camera.yaw + yaw + 180.0).rem_euclid(360.0) - 180.0;
        camera.pitch = (camera.pitch + pitch).clamp(-90.0, 90.0);
    }

    // Skin parts

    /// Changes the user's skin parts, if there's a change, and shows them.
    pub fn change_parts(&mut self, change: Option<SkinPartChange>, cx: &mut Context<Self>) {
        let (channel, parts) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::SkinParts { change, channel });
        self.parts_task = cx.spawn(async move |page, cx| {
            let Ok(parts) = parts.await else { return };
            let parts = cx.background_spawn(async move { shown_parts(parts) }).await;
            _ = page.update(cx, |page, cx| {
                page.show_parts(parts, cx);
                cx.notify();
            });
        });
    }

    fn show_parts(&mut self, parts: Vec<ShownPart>, cx: &mut App) {
        for old in std::mem::replace(&mut self.parts, parts) {
            cx.drop_image(old.picture, None);
        }
    }

    /// Puts a part on the skin, on a layer of its own.
    pub fn add_part(&mut self, name: Arc<str>, image: &image::RgbaImage, slim: bool, cx: &mut Context<Self>) {
        let pieces = Piece::in_image(image, &crate::skin_renderer::edit::Layout::new(slim));
        let has_outer = pieces.iter().any(|piece| piece.is_outer());
        self.change(cx, |document| document.add_part(name, image, slim, false));
        // Otherwise the part wouldn't be visible.
        self.set_surface(if has_outer { Surface::Outer } else { Surface::Body }, cx);
        cx.notify();
    }

    fn import_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t::skin_editor::parts::choose_file().into()),
        };
        let paths = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |page, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            for path in paths {
                let png = std::fs::read(&path).ok();
                let name: Arc<str> = path.file_stem().unwrap_or_default().to_string_lossy().into();
                _ = page.update_in(cx, |page, window, cx| {
                    let Some(image) = png.as_deref().and_then(texture::read) else {
                        window.push_notification((NotificationType::Error, t::skin_editor::parts::not_a_skin()), cx);
                        return;
                    };
                    let slim = texture::part_is_slim(&image);
                    if texture::is_whole_skin(&image) {
                        // Only a part of it is wanted.
                        crate::modals::skin_part::open_from_skin(
                            Some(UniqueBytes::new(&texture::write(&image))),
                            page.data.clone(),
                            cx.weak_entity(),
                            window,
                            cx,
                        );
                        return;
                    }
                    let image = if slim {
                        texture::convert_arms(&image, false)
                    } else {
                        image
                    };
                    page.change_parts(
                        Some(SkinPartChange::Add {
                            name,
                            png: texture::write(&image).into(),
                        }),
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    // Saving

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_task.is_some() {
            return;
        }
        let (revision, png) = self.change(cx, |document| {
            document.apply_adjustment();
            document.end_stroke();
            (document.revision(), texture::write(&document.export()))
        });
        let (channel, saved) = tokio::sync::oneshot::channel();
        self.data.backend_handle.send(MessageToBackend::SaveEditedSkin {
            name: t::skin_editor::file_name().into(),
            png: png.into(),
            replace: self.session.read(cx).file(),
            channel,
        });
        self.save_task = Some(cx.spawn_in(window, async move |page, cx| {
            let saved = saved.await;
            _ = page.update_in(cx, |page, window, cx| {
                page.save_task = None;
                cx.notify();
                match saved {
                    Ok(Ok(saved)) => {
                        page.session.update(cx, |session, cx| session.was_saved(revision, &saved, cx));
                        window.push_notification(saved_notification(), cx);
                    },
                    Ok(Err(err)) => window.push_notification(
                        (NotificationType::Error, SharedString::from(t::skin_editor::not_saved(&err))),
                        cx,
                    ),
                    // Pandora is closing.
                    Err(_) => {},
                }
            });
        }));
        cx.notify();
    }

    fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let png = texture::write(&self.session.read(cx).document.export());
        save_png(t::skin_editor::file_name(), png, window, cx);
    }

    // The bar at the top

    fn icon_toggle(
        &self,
        id: &'static str,
        icon: PandoraIcon,
        on: bool,
        tooltip: &'static str,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        Button::new(id)
            .w(ICON_BUTTON)
            .icon(icon)
            .selected(on)
            .tooltip(tooltip)
            .on_click(cx.listener(move |page, _, _, cx| {
                toggle(page);
                cx.notify();
            }))
            .pixel(PxButtonKind::Ghost)
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let (can_undo, can_redo) = (session.document.can_undo(), session.document.can_redo());
        let (slim, changed) = (session.document.slim(), session.is_changed());
        let page = cx.entity();
        h_flex()
            .w_full()
            .flex_wrap()
            .gap_x_3()
            .gap_y_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("undo")
                            .w(ICON_BUTTON)
                            .icon(PandoraIcon::Undo2)
                            .disabled(!can_undo)
                            .tooltip(t::skin_editor::undo())
                            .on_click(cx.listener(|page, _, _, cx| page.change(cx, Document::undo)))
                            .pixel_if(can_undo, PxButtonKind::Ghost),
                    )
                    .child(
                        Button::new("redo")
                            .w(ICON_BUTTON)
                            .icon(PandoraIcon::Redo2)
                            .disabled(!can_redo)
                            .tooltip(t::skin_editor::redo())
                            .on_click(cx.listener(|page, _, _, cx| page.change(cx, Document::redo)))
                            .pixel_if(can_redo, PxButtonKind::Ghost),
                    ),
            )
            .child(
                PxSegmented::new("surface")
                    .item(t::skin_editor::body(), None)
                    .item(t::skin_editor::outer(), None)
                    .selected((self.view.surface == Surface::Outer) as usize)
                    .on_select(
                        cx.listener(|page, index: &usize, _, cx| {
                            page.set_surface(if *index == 0 { Surface::Body } else { Surface::Outer }, cx);
                        })
                        .by_value(),
                    ),
            )
            .child(
                PxSegmented::new("view")
                    .item(t::skin_editor::model(), None)
                    .item(t::skin_editor::flat(), None)
                    .selected(self.view.flat as usize)
                    .on_select(
                        cx.listener(|page, index: &usize, _, cx| {
                            page.view.flat = *index == 1;
                            page.view.camera = Camera {
                                zoom: 1.0,
                                pan: (0.0, 0.0),
                                ..page.view.camera
                            };
                            page.hover = None;
                            cx.notify();
                        })
                        .by_value(),
                    ),
            )
            .child(
                PxSegmented::new("arms")
                    .item(t::skins::player_model::classic(), None)
                    .item(t::skins::player_model::slim(), None)
                    .selected(slim as usize)
                    .on_select(
                        cx.listener(|page, index: &usize, _, cx| {
                            page.change(cx, |document| document.set_slim(*index == 1))
                        })
                        .by_value(),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(self.icon_toggle(
                        "mirror",
                        PandoraIcon::FlipHorizontal2,
                        self.mirror,
                        t::skin_editor::mirror(),
                        |page| page.mirror ^= true,
                        cx,
                    ))
                    .child(self.icon_toggle(
                        "grid",
                        PandoraIcon::Grid2x2,
                        self.view.grid,
                        t::skin_editor::grid(),
                        |page| page.view.grid ^= true,
                        cx,
                    ))
                    .child(self.icon_toggle(
                        "spread",
                        PandoraIcon::Expand,
                        self.view.spread,
                        t::skin_editor::spread(),
                        |page| page.view.spread ^= true,
                        cx,
                    )),
            )
            .child(div().flex_1())
            .child(
                Button::new("more")
                    .w(ICON_BUTTON)
                    .icon(PandoraIcon::Ellipsis)
                    .pixel(PxButtonKind::Ghost)
                    .dropdown_menu(move |menu, window, _| {
                        menu.item(
                            PopupMenuItem::new(t::skin_editor::save_file())
                                .on_click(window.listener_for(&page, |page, _, window, cx| page.save_file(window, cx))),
                        )
                        .item(
                            PopupMenuItem::new(t::skin_editor::new_skin())
                                .on_click(|_, window, cx| skin_editor::edit_new(window, cx)),
                        )
                    }),
            )
            .child(
                PxButton::new("save-skin")
                    .primary()
                    .label(t::skin_editor::save())
                    .disabled(self.save_task.is_some() || !changed)
                    .on_click(cx.listener(|page, _, window, cx| page.save(window, cx))),
            )
    }

    // The tools on the left

    fn render_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tools = Tool::ALL.into_iter().enumerate().map(|(index, tool)| {
            let (icon, tooltip) = match tool {
                Tool::Pencil => (PandoraIcon::Pencil, t::skin_editor::tool::pencil()),
                Tool::Eraser => (PandoraIcon::Eraser, t::skin_editor::tool::eraser()),
                Tool::AutoTone => (PandoraIcon::WandSparkles, t::skin_editor::tool::auto_tone()),
                Tool::Fill => (PandoraIcon::PaintBucket, t::skin_editor::tool::fill()),
                Tool::Darken => (PandoraIcon::Moon, t::skin_editor::tool::darken()),
                Tool::Lighten => (PandoraIcon::Sun, t::skin_editor::tool::lighten()),
                Tool::Picker => (PandoraIcon::Pipette, t::skin_editor::tool::picker()),
                Tool::Select => (PandoraIcon::SquareDashed, t::skin_editor::tool::select()),
            };
            Button::new(("tool", index))
                .w(ICON_BUTTON)
                .icon(icon)
                .selected(self.tool == tool)
                .tooltip(tooltip)
                .on_click(cx.listener(move |page, _, window, cx| {
                    page.choose_tool(tool, cx);
                    page.focus_handle.focus(window, cx);
                }))
                .pixel(PxButtonKind::Ghost)
        });
        v_flex()
            .h_full()
            .flex_none()
            .items_center()
            .gap_1()
            .children(tools.collect::<Vec<_>>())
            .child(div().flex_1())
            .child(self.render_figure(cx))
    }

    /// A small player whose body parts can be hidden with a click.
    fn render_figure(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = token_color("text-muted", cx).unwrap_or(cx.theme().muted_foreground);
        let hidden = token_color("bg-active", cx).unwrap_or(cx.theme().muted);
        let hover = token_color("text", cx).unwrap_or(cx.theme().foreground);
        // The player looks at you, so their right arm is on the left.
        let places = [
            (Limb::Head, 9.0, 0.0, 14.0, 14.0),
            (Limb::Body, 9.0, 15.0, 14.0, 20.0),
            (Limb::RightArm, 1.0, 15.0, 7.0, 20.0),
            (Limb::LeftArm, 24.0, 15.0, 7.0, 20.0),
            (Limb::RightLeg, 9.0, 36.0, 6.5, 20.0),
            (Limb::LeftLeg, 16.5, 36.0, 6.5, 20.0),
        ];
        div()
            .relative()
            .w(px(32.0))
            .h(px(56.0))
            .flex_none()
            .children(places.map(|(limb, x, y, width, height)| {
                let bit = 1 << limb as u8;
                let color = if self.view.hidden & bit == 0 { shown } else { hidden };
                div()
                    .id(("limb", limb as usize))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(width))
                    .h(px(height))
                    .bg(color)
                    .when(!is_pixel(cx), |this| this.rounded(px(2.0)))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new(t::skin_editor::hide_limb()).build(window, cx)
                    })
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.view.hidden ^= bit;
                        page.hover = None;
                        cx.notify();
                    }))
            }))
    }
}

/// `on_select` of tabs passes the index itself, `cx.listener` makes handlers for references.
trait ByValue {
    fn by_value(self) -> impl Fn(usize, &mut Window, &mut App) + 'static;
}

impl<F: Fn(&usize, &mut Window, &mut App) + 'static> ByValue for F {
    fn by_value(self) -> impl Fn(usize, &mut Window, &mut App) + 'static {
        move |index, window, cx| self(&index, window, cx)
    }
}

fn saved_notification() -> Notification {
    Notification::new()
        .with_type(NotificationType::Success)
        .message(t::skin_editor::saved())
        .action(|_, _, cx| {
            Button::new("show-saved-skin").label(t::skin_editor::show_saved()).on_click(cx.listener(
                |notification, _, window, cx| {
                    notification.dismiss(window, cx);
                    crate::root::switch_page(crate::ui::PageType::Skins, &[crate::ui::PageType::Library], window, cx);
                },
            ))
        })
        // It covers the save button.
        .autohide(true)
}

/// Asks where to save a picture.
pub fn save_png(name: &str, png: Vec<u8>, window: &mut Window, cx: &mut App) {
    let downloads = directories::UserDirs::new()
        .map(|dirs| dirs.download_dir().unwrap_or(dirs.home_dir()).to_path_buf())
        .unwrap_or_default();
    let path = cx.prompt_for_new_path(&downloads, Some(&format!("{name}.png")));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(mut path))) = path.await else { return };
            if path.extension().is_none() {
                path.set_extension("png");
            }
            if let Err(err) = std::fs::write(&path, png) {
                _ = cx.update(|window, cx| {
                    window.push_notification(
                        (NotificationType::Error, SharedString::from(t::skin_editor::not_saved(&err.to_string()))),
                        cx,
                    );
                });
            }
        })
        .detach();
}

impl Page for SkinEditorPage {
    fn controls(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }

    fn scrollable(&self, _: &App) -> bool {
        false
    }
}

impl Render for SkinEditorPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = token_color("border", cx).unwrap_or(cx.theme().border);
        let sunken = token_color("bg-sunken", cx).unwrap_or(cx.theme().background);
        let canvas = Frame::new(FrameColors {
            fill: Some(sunken),
            border: Some(border),
            ..Default::default()
        })
        .large()
        .render("skin-canvas", self.render_canvas(cx), cx)
        .flex_1()
        .min_w_0()
        .h_full();
        let tabs = PxTabs::new("skin-editor-tabs")
            .tab(t::skin_editor::paint_tab())
            .tab(t::skin_editor::layers_tab())
            .tab(t::skin_editor::parts::title())
            .selected(self.tab)
            .on_select(
                cx.listener(|page, index: &usize, _, cx| {
                    page.tab = *index;
                    cx.notify();
                })
                .by_value(),
            );
        let panel = match self.tab {
            0 => self.render_paint(cx).into_any_element(),
            1 => self.render_layers(cx).into_any_element(),
            _ => self.render_parts(window, cx).into_any_element(),
        };
        v_flex()
            .id("skin-editor")
            .size_full()
            .min_h_0()
            .p_4()
            .gap_3()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|page, event: &KeyUpEvent, _, _| {
                if event.keystroke.key == "space" {
                    page.moving_camera = false;
                }
            }))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|page, _, _, cx| page.end_drag(cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|page, _, _, cx| page.end_drag(cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|page, _, _, cx| page.end_drag(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|page, _, _, cx| page.end_drag(cx)))
            .child(self.render_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(self.render_tools(cx))
                    .child(canvas)
                    .child(
                        v_flex().w(px(292.0)).flex_none().h_full().gap_3().child(tabs).child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(v_flex().size_full().overflow_y_scrollbar().child(div().pr_5().child(panel))),
                        ),
                    ),
            )
    }
}
