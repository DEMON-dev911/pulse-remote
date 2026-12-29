//! Turns dashboard events into OS input. Runs on the main thread: macOS keyboard layout
//! lookups abort the process when called from a secondary thread.

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::Receiver,
        Arc,
    },
};

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct Event {
    pub event: String,
    /// Position as a fraction of the primary screen, 0..1.
    pub x: f64,
    pub y: f64,
    pub dx: i32,
    pub dy: i32,
    pub button: u8,
    pub key: String,
    pub code: String,
    /// Ctrl or Meta is held, so a character is a shortcut rather than text.
    pub shortcut: bool,
}

/// Bumped on every revocation, so events still queued from before it are never injected.
pub type Epoch = Arc<AtomicU64>;

pub enum Cmd {
    Apply(u64, Event),
    ReleaseAll,
}

#[derive(Debug, PartialEq)]
pub enum Typed {
    Text(String),
    Key(Key),
}

pub fn translate(key: &str, shortcut: bool) -> Option<Typed> {
    let named = match key {
        "Enter" => Key::Return,
        "Backspace" => Key::Backspace,
        "Tab" => Key::Tab,
        "Escape" => Key::Escape,
        "Delete" => Key::Delete,
        "ArrowUp" => Key::UpArrow,
        "ArrowDown" => Key::DownArrow,
        "ArrowLeft" => Key::LeftArrow,
        "ArrowRight" => Key::RightArrow,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Shift" => Key::Shift,
        "Control" => Key::Control,
        "Alt" => Key::Alt,
        "Meta" => Key::Meta,
        "CapsLock" => Key::CapsLock,
        " " => Key::Space,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        _ => {
            let mut chars = key.chars();
            let (c, rest) = (chars.next()?, chars.next());
            if rest.is_some() {
                return None;
            }
            // Typing as text is layout independent; shortcuts need the real (unshifted) key.
            return Some(if shortcut {
                Typed::Key(Key::Unicode(c.to_ascii_lowercase()))
            } else {
                Typed::Text(c.to_string())
            });
        }
    };
    Some(Typed::Key(named))
}

fn button(n: u8) -> Button {
    match n {
        1 => Button::Middle,
        2 => Button::Right,
        _ => Button::Left,
    }
}

struct Injector {
    enigo: Enigo,
    /// Keyed by the physical key, so a release matches its press even if modifiers changed.
    keys: HashMap<String, Key>,
    buttons: Vec<u8>,
}

impl Injector {
    fn apply(&mut self, e: Event) -> Result<(), enigo::InputError> {
        match e.event.as_str() {
            "move" | "down" | "up" => {
                let (w, h) = self.enigo.main_display()?;
                let at = |f: f64, len: i32| (f.clamp(0.0, 1.0) * f64::from(len - 1)).round() as i32;
                self.enigo.move_mouse(at(e.x, w), at(e.y, h), Coordinate::Abs)?;
                if e.event == "down" {
                    self.enigo.button(button(e.button), Direction::Press)?;
                    self.buttons.push(e.button);
                } else if e.event == "up" {
                    self.enigo.button(button(e.button), Direction::Release)?;
                    self.buttons.retain(|b| *b != e.button);
                }
            }
            "scroll" => {
                if e.dy != 0 {
                    self.enigo.scroll(e.dy.clamp(-20, 20), Axis::Vertical)?;
                }
                if e.dx != 0 {
                    self.enigo.scroll(e.dx.clamp(-20, 20), Axis::Horizontal)?;
                }
            }
            "keydown" => match translate(&e.key, e.shortcut) {
                Some(Typed::Text(t)) => self.enigo.text(&t)?,
                Some(Typed::Key(k)) => {
                    self.enigo.key(k, Direction::Press)?;
                    self.keys.insert(e.code, k);
                }
                None => {}
            },
            "keyup" => {
                if let Some(k) = self.keys.remove(&e.code) {
                    self.enigo.key(k, Direction::Release)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn release_all(&mut self) {
        for (_, k) in std::mem::take(&mut self.keys) {
            let _ = self.enigo.key(k, Direction::Release);
        }
        for b in std::mem::take(&mut self.buttons) {
            let _ = self.enigo.button(button(b), Direction::Release);
        }
    }
}

/// Blocks until every sender is gone.
pub fn run(commands: Receiver<Cmd>, epoch: Epoch) {
    let mut injector: Option<Injector> = None;
    for cmd in commands {
        match cmd {
            Cmd::ReleaseAll => {
                if let Some(i) = injector.as_mut() {
                    i.release_all();
                }
            }
            Cmd::Apply(sent, event) => {
                if sent != epoch.load(Ordering::SeqCst) {
                    continue;
                }
                if injector.is_none() {
                    let settings = Settings { open_prompt_to_get_permissions: false, ..Default::default() };
                    match Enigo::new(&settings) {
                        Ok(enigo) => injector = Some(Injector { enigo, keys: HashMap::new(), buttons: vec![] }),
                        Err(e) => {
                            crate::log!("cannot control input: {e} (run `pulse-agent permissions`)");
                            continue;
                        }
                    }
                }
                if let Some(Err(e)) = injector.as_mut().map(|i| i.apply(event)) {
                    crate::log!("input event failed: {e}");
                }
            }
        }
    }
    if let Some(i) = injector.as_mut() {
        i.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_type_as_text_but_shortcuts_press_keys() {
        assert_eq!(translate("A", false), Some(Typed::Text("A".into())));
        assert_eq!(translate("C", true), Some(Typed::Key(Key::Unicode('c'))));
        assert_eq!(translate("Enter", false), Some(Typed::Key(Key::Return)));
        assert_eq!(translate("Dead", false), None);
    }
}
