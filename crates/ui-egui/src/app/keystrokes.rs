//! Hands the keys of a slow frame over in steps.
//!
//! A slow frame brings several keystrokes at once. The grid and the cell editor each look at a
//! whole frame: the first letter opens the editor, Enter closes it wherever it stands among the
//! letters. So a frame may hold only keys that belong together; the rest waits, in order, for the
//! next frame. Without this, `12 Enter 30 Enter` typed quickly stored `1` and nothing else.
use super::SheetApp;
use egui::{Event, ImeEvent, Key};
use std::collections::VecDeque;

/// Input waiting for its frame.
#[derive(Default)]
pub(crate) struct Keystrokes {
    waiting: VecDeque<Event>,
    /// `cumulative_pass_nr` when keys were last handed over. A hidden window runs no pass and
    /// keeps that input, so nothing may be added to it until a pass has taken it.
    handed_at_pass: Option<u64>,
}

/// What takes the keys now.
#[derive(Clone, Copy, PartialEq)]
enum Taker {
    /// The grid, or a widget this module knows nothing about.
    Grid,
    /// A cell editor opened by typing: an arrow key ends the entry.
    Entry,
    /// A text field: letters and caret keys stay in it.
    Field,
}

/// An input event that can change what takes the next one.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Letter,
    /// A key that acts instead of typing.
    Act(Key),
    /// A key with Ctrl or Cmd.
    Chord(Key),
    Clipboard,
    Click,
}

/// The step `event` is, if it is one. Every other event belongs to the step before it.
fn step(event: &Event) -> Option<Step> {
    match event {
        Event::Text(text) | Event::Ime(ImeEvent::Commit(text)) if !text.is_empty() && !text.chars().any(char::is_control) => Some(Step::Letter),
        Event::Key { key, pressed: true, modifiers: m, .. } if (m.ctrl || m.command) && !m.alt => Some(Step::Chord(*key)),
        Event::Key { key, pressed: true, .. } if acts(*key) => Some(Step::Act(*key)),
        Event::Copy | Event::Cut | Event::Paste(_) | Event::PasteImage(_) => Some(Step::Clipboard),
        Event::PointerButton { pressed: true, .. } => Some(Step::Click),
        _ => None,
    }
}

/// Keys that type no character. (Space does: it stays with its text.)
fn acts(key: Key) -> bool {
    moves(key) || matches!(key, Key::Enter | Key::Tab | Key::Escape | Key::Backspace | Key::Delete | Key::F2 | Key::F4)
}

fn moves(key: Key) -> bool {
    matches!(
        key,
        Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End | Key::PageUp | Key::PageDown
    )
}

/// Whether `next` may come in the same frame as `last`. Repeats of a held key share a frame where
/// that is safe, or the cursor would run on after the key is released in a slow workbook.
fn together(last: Step, next: Step, taker: Taker) -> bool {
    match (last, next) {
        (Step::Letter, Step::Letter) => taker != Taker::Grid,
        (Step::Act(a), Step::Act(b)) if a == b => match a {
            Key::Backspace | Key::Delete => taker != Taker::Grid,
            _ => moves(a) && taker != Taker::Entry,
        },
        (Step::Chord(a), Step::Chord(b)) => a == b && taker == Taker::Grid,
        // The browser reports Ctrl+C as a key and as a copy.
        (Step::Chord(_), Step::Clipboard) | (Step::Click, Step::Click) => true,
        _ => false,
    }
}

/// How many of `events` go into this frame.
fn first_frame<'a>(events: impl Iterator<Item = &'a Event>, taker: Taker) -> (usize, Option<Step>) {
    let mut last = None;
    let mut count = 0;
    for event in events {
        match (last, step(event)) {
            (Some(last), Some(next)) if !together(last, next, taker) => break,
            // Releasing Shift right after Shift+Enter must not turn it into Enter.
            (Some(Step::Act(_) | Step::Chord(_) | Step::Click), None) if matches!(event, Event::ModifiersChanged(_)) => break,
            (_, next) => last = next.or(last),
        }
        count += 1;
    }
    (count, last)
}

impl Keystrokes {
    /// Leaves in `events` what this frame may take, after `pass` completed passes. Returns whether more is waiting.
    fn hand_over(&mut self, events: &mut Vec<Event>, taker: Taker, pass: u64) -> bool {
        self.waiting.extend(events.drain(..));
        if self.handed_at_pass != Some(pass) {
            let (count, last) = first_frame(self.waiting.iter(), taker);
            events.extend(self.waiting.drain(..count));
            self.handed_at_pass = last.map(|_| pass);
        }
        !self.waiting.is_empty()
    }
}

impl SheetApp {
    /// Keeps back the keys that must wait for the next frame.
    pub(super) fn hand_over_keystrokes(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if raw.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        let taker = match &self.editor {
            Some(editor) if editor.enter_mode => Taker::Entry,
            Some(_) => Taker::Field,
            None if self.text_box_editor.is_some() || self.dialog.is_some() => Taker::Field,
            None => Taker::Grid,
        };
        if self.keystrokes.hand_over(&mut raw.events, taker, ctx.cumulative_pass_nr()) {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Modifiers;

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn letter(text: &str) -> Event {
        Event::Text(text.into())
    }

    /// The frames `events` arrive in, all sent at once to `taker`.
    fn frames(events: &[Event], taker: Taker) -> Vec<Vec<Event>> {
        let mut keys = Keystrokes::default();
        let mut raw = events.to_vec();
        let mut frames = Vec::new();
        for pass in 0.. {
            let more = keys.hand_over(&mut raw, taker, pass);
            frames.push(std::mem::take(&mut raw));
            if !more {
                break;
            }
        }
        assert_eq!(frames.concat(), events, "nothing is lost and the order stays");
        frames
    }

    #[test]
    fn letters_share_a_frame_only_in_a_field() {
        let typed = [letter("1"), letter("2"), press(Key::Enter, Modifiers::NONE), letter("3")];
        assert_eq!(frames(&typed, Taker::Grid).len(), 4);
        assert_eq!(frames(&typed, Taker::Entry), [typed[..2].to_vec(), typed[2..3].to_vec(), typed[3..].to_vec()]);
    }

    #[test]
    fn a_letter_stays_with_its_key_and_a_shortcut_with_its_modifiers() {
        let shift_space = [letter(" "), press(Key::Space, Modifiers::SHIFT)];
        assert_eq!(frames(&shift_space, Taker::Grid).len(), 1);
        let shift_enter = [press(Key::Enter, Modifiers::SHIFT), Event::ModifiersChanged(Modifiers::NONE)];
        assert_eq!(frames(&shift_enter, Taker::Entry).len(), 2);
        let copy = [press(Key::C, Modifiers::CTRL), Event::Copy, letter("5")];
        assert_eq!(frames(&copy, Taker::Grid), [copy[..2].to_vec(), copy[2..].to_vec()]);
    }

    #[test]
    fn a_held_key_does_not_lag_behind() {
        let down = vec![press(Key::ArrowDown, Modifiers::NONE); 9];
        assert_eq!(frames(&down, Taker::Grid).len(), 1);
        assert_eq!(frames(&vec![press(Key::Backspace, Modifiers::NONE); 9], Taker::Field).len(), 1);
    }

    #[test]
    fn input_that_no_pass_has_taken_gets_nothing_added() {
        let mut keys = Keystrokes::default();
        let mut raw = vec![letter("1"), letter("2")];
        assert!(keys.hand_over(&mut raw, Taker::Grid, 7));
        assert_eq!(raw, [letter("1")]);
        let mut raw = vec![letter("3")];
        assert!(keys.hand_over(&mut raw, Taker::Grid, 7), "the same pass: the window is hidden");
        assert!(raw.is_empty());
        assert!(keys.hand_over(&mut raw, Taker::Grid, 8));
        assert_eq!(raw, [letter("2")]);
    }
}
