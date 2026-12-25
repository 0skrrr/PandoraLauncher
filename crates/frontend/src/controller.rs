//! Using Pandora with a game controller. The D-pad and left stick move the keyboard focus,
//! the other buttons press the keys that already do the same, so nothing else has to know
//! about controllers.

use std::time::{Duration, Instant};

use futures::{StreamExt, channel::mpsc};
use gilrs::{Axis, Button, EventType, Gilrs};
use gpui::{
    App, KeyUpEvent, Keystroke, Modifiers, PlatformInput, ScrollDelta, ScrollWheelEvent, TouchPhase, Window, point, px,
};

use crate::{Backwards, OpenSettings};

/// How far a stick has to be pushed to count, and how far back it has to come to be let go.
const PUSHED: f32 = 0.6;
const LET_GO: f32 = 0.4;
const FIRST_REPEAT: Duration = Duration::from_millis(400);
const REPEAT: Duration = Duration::from_millis(120);
const SCROLL_REPEAT: Duration = Duration::from_millis(30);
const SCROLL_STEP: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Up,
    Down,
    Left,
    Right,
    /// Scrolls by this part of a step, up is positive.
    Scroll(f32),
    Select,
    Back,
    Settings,
}

/// What is held down, for repeating it.
#[derive(Default)]
struct Held {
    pad: Option<(Button, Press, Instant)>,
    stick: Option<(Axis, Press, Instant)>,
    scroll: Option<(f32, Instant)>,
}

impl Held {
    fn event(&mut self, event: EventType, now: Instant) -> Option<Press> {
        match event {
            EventType::ButtonPressed(button, _) => self.button(button, now),
            EventType::ButtonReleased(button, _) => {
                self.pad.take_if(|(held, ..)| *held == button);
                None
            },
            EventType::AxisChanged(axis, value, _) => self.axis(axis, value, now),
            EventType::Disconnected => {
                *self = Self::default();
                None
            },
            _ => None,
        }
    }

    fn button(&mut self, button: Button, now: Instant) -> Option<Press> {
        let press = match button {
            Button::DPadUp => Press::Up,
            Button::DPadDown => Press::Down,
            Button::DPadLeft => Press::Left,
            Button::DPadRight => Press::Right,
            Button::South => return Some(Press::Select),
            Button::East => return Some(Press::Back),
            Button::Start => return Some(Press::Settings),
            _ => return None,
        };
        self.pad = Some((button, press, now + FIRST_REPEAT));
        Some(press)
    }

    fn axis(&mut self, axis: Axis, value: f32, now: Instant) -> Option<Press> {
        let press = match (axis, value > 0.0) {
            (Axis::LeftStickX, true) => Press::Right,
            (Axis::LeftStickX, false) => Press::Left,
            (Axis::LeftStickY, true) => Press::Up,
            (Axis::LeftStickY, false) => Press::Down,
            (Axis::RightStickY, _) => {
                let next = self.scroll.map_or(now, |(_, next)| next);
                self.scroll = (value.abs() > 0.2).then_some((value, next));
                return None;
            },
            _ => return None,
        };
        if let Some((held, held_press, _)) = self.stick {
            // Until the stick is let go or pushed the other way, it's one press.
            if held != axis || (value.abs() >= LET_GO && held_press == press) {
                return None;
            }
            self.stick = None;
        }
        if value.abs() < PUSHED {
            return None;
        }
        self.stick = Some((axis, press, now + FIRST_REPEAT));
        Some(press)
    }

    /// What has to be repeated by now.
    fn due(&mut self, now: Instant) -> Vec<Press> {
        let mut due = Vec::new();
        let pad = self.pad.as_mut().map(|(_, press, next)| (*press, next));
        let stick = self.stick.as_mut().map(|(_, press, next)| (*press, next));
        for (press, next) in [pad, stick].into_iter().flatten() {
            if *next <= now {
                *next = now + REPEAT;
                due.push(press);
            }
        }
        if let Some((value, next)) = &mut self.scroll
            && *next <= now
        {
            *next = now + SCROLL_REPEAT;
            due.push(Press::Scroll(*value));
        }
        due
    }

    /// How long until something has to be repeated. `None` waits for the controller.
    fn wait(&self, now: Instant) -> Option<Duration> {
        let next = [
            self.pad.map(|held| held.2),
            self.stick.map(|held| held.2),
            self.scroll.map(|held| held.1),
        ];
        next.into_iter().flatten().min().map(|next| next.saturating_duration_since(now))
    }
}

pub fn start(cx: &mut App) {
    let (send, mut recv) = mpsc::unbounded();

    let thread = std::thread::Builder::new().name("controller".into()).spawn(move || {
        let mut gilrs = match Gilrs::new() {
            Ok(gilrs) => gilrs,
            Err(error) => {
                log::warn!("Controllers can't be used: {error}");
                return;
            },
        };
        let mut held = Held::default();
        loop {
            let event = gilrs.next_event_blocking(held.wait(Instant::now()));
            let now = Instant::now();
            let pressed = event.and_then(|event| held.event(event.event, now));
            for press in pressed.into_iter().chain(held.due(now)) {
                if send.unbounded_send(press).is_err() {
                    return;
                }
            }
        }
    });
    if let Err(error) = thread {
        log::warn!("Controllers can't be used: {error}");
    }

    cx.spawn(async move |cx| {
        while let Some(press) = recv.next().await {
            cx.update(|cx| {
                // Only the window in front: a running game gets the same presses.
                let Some(window) = cx.active_window() else { return };
                _ = window.update(cx, |_, window, cx| {
                    if window.is_window_active() {
                        handle(press, window, cx);
                    }
                });
            });
        }
    })
    .detach();
}

fn handle(press: Press, window: &mut Window, cx: &mut App) {
    match press {
        Press::Up => step("up", "shift-tab", window, cx),
        Press::Down => step("down", "tab", window, cx),
        Press::Left => step("left", "shift-tab", window, cx),
        Press::Right => step("right", "tab", window, cx),
        Press::Scroll(amount) => {
            let size = window.viewport_size();
            window.dispatch_event(
                PlatformInput::ScrollWheel(ScrollWheelEvent {
                    position: point(size.width / 2.0, size.height / 2.0),
                    delta: ScrollDelta::Pixels(point(px(0.0), px(amount * SCROLL_STEP))),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                }),
                cx,
            );
        },
        Press::Select => select(window, cx),
        // Closes a menu or dialog. With none open, it goes back a page.
        Press::Back => {
            if !key("escape", window, cx) {
                window.dispatch_action(Box::new(Backwards), cx);
            }
        },
        Press::Settings => window.dispatch_action(Box::new(OpenSettings), cx),
    }
}

fn is_inside(name: &str, window: &Window) -> bool {
    window.context_stack().iter().any(|context| context.contains(name))
}

fn in_open_menu(window: &Window) -> bool {
    is_inside("PopupMenu", window) || (is_inside("Select", window) && is_inside("List", window))
}

/// Moves through an open menu with the arrow keys. Everywhere else the focus moves, with Tab
/// because that stays inside an open dialog.
fn step(arrow: &str, tab: &str, window: &mut Window, cx: &mut App) {
    if !(in_open_menu(window) && key(arrow, window, cx)) {
        key(tab, window, cx);
    }
}

/// Presses what has the focus. Enter would confirm the whole dialog, so buttons get Space.
fn select(window: &mut Window, cx: &mut App) {
    if in_open_menu(window) {
        key("enter", window, cx);
    } else if is_inside("Select", window) {
        key("down", window, cx);
    } else if !is_inside("Input", window)
        && let Ok(keystroke) = Keystroke::parse("space")
    {
        window.dispatch_keystroke(keystroke.clone(), cx);
        // The press counts when the key comes back up.
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    }
}

/// Presses a key and returns whether something used it.
fn key(key: &str, window: &mut Window, cx: &mut App) -> bool {
    Keystroke::parse(key).is_ok_and(|key| window.dispatch_keystroke(key, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_button_repeats() {
        let start = Instant::now();
        let mut held = Held::default();
        assert_eq!(held.button(Button::DPadDown, start), Some(Press::Down));
        assert_eq!(held.wait(start), Some(FIRST_REPEAT));
        assert!(held.due(start).is_empty());
        assert_eq!(held.due(start + FIRST_REPEAT), [Press::Down]);
        assert_eq!(held.wait(start + FIRST_REPEAT), Some(REPEAT));
        held.event(EventType::Disconnected, start);
        assert_eq!(held.wait(start), None);
        // These do something once.
        assert_eq!(held.button(Button::South, start), Some(Press::Select));
        assert_eq!(held.wait(start), None);
    }

    #[test]
    fn a_stick_is_one_press_until_let_go() {
        let start = Instant::now();
        let mut held = Held::default();
        assert_eq!(held.axis(Axis::LeftStickY, -0.5, start), None);
        assert_eq!(held.axis(Axis::LeftStickY, -0.7, start), Some(Press::Down));
        assert_eq!(held.axis(Axis::LeftStickY, -0.9, start), None);
        assert_eq!(held.axis(Axis::LeftStickX, 0.8, start), None);
        assert_eq!(held.axis(Axis::LeftStickY, 0.9, start), Some(Press::Up));
        assert_eq!(held.axis(Axis::LeftStickY, 0.0, start), None);
        assert_eq!(held.wait(start), None);

        assert_eq!(held.axis(Axis::RightStickY, 0.5, start), None);
        assert_eq!(held.due(start), [Press::Scroll(0.5)]);
        held.axis(Axis::RightStickY, 0.0, start);
        assert_eq!(held.wait(start), None);
    }
}
