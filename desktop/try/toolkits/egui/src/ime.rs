//! Between the input method protocol, which counts bytes, and egui, which counts characters and
//! keeps the preedit text inside the text of the field.

use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use egui::{Event, ImeEvent};
use try_shell::ime::{Field, Step};

#[derive(Default)]
pub struct Text {
    /// What egui said about the field in the last frame.
    pub output: Option<egui::output::IMEOutput>,
    pub cursor: Option<CCursorRange>,
    pub id: Option<egui::Id>,
    /// The preedit text that is in the field now.
    preedit: String,
    pub logged: String,
}

/// The byte offset of character `n`.
fn byte(text: &str, n: usize) -> usize {
    text.char_indices().nth(n).map_or(text.len(), |(at, _)| at)
}

impl Text {
    /// The text without the preedit text, with the cursor and the anchor in bytes.
    fn surrounding(&self, text: &str) -> (String, usize, usize) {
        let (mut from, mut to) = match self.cursor {
            Some(c) => (c.secondary.index.0, c.primary.index.0),
            None => (text.chars().count(), text.chars().count()),
        };
        let mut text = text.to_owned();
        if !self.preedit.is_empty() {
            let start = from.min(to);
            let (a, b) = (byte(&text, start), byte(&text, start + self.preedit.chars().count()));
            text.replace_range(a..b, "");
            (from, to) = (start, start);
        }
        let (cursor, anchor) = (byte(&text, to), byte(&text, from));
        (text, cursor, anchor)
    }

    /// What egui says about the field after a frame.
    pub fn frame(&mut self, output: Option<egui::output::IMEOutput>) {
        // After a click elsewhere egui keeps the preedit text, and it is ordinary text from then on.
        if output.is_some_and(|o| o.should_interrupt_composition) {
            self.preedit.clear();
        }
        self.output = output;
    }

    /// The field goes away, so the preedit text was never typed.
    pub fn cancel(&mut self, text: &mut String, ctx: &egui::Context) {
        if self.preedit.is_empty() {
            return;
        }
        let (without, cursor, _) = self.surrounding(text);
        // egui still has the preedit text selected. Put the cursor where the text was.
        if let Some(id) = self.id
            && let Some(mut state) = TextEditState::load(ctx, id)
        {
            let at = without[..cursor].chars().count();
            state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(at))));
            state.store(ctx, id);
        }
        *text = without;
        self.preedit.clear();
    }

    pub fn field(&self, text: &str) -> Option<Field> {
        let output = self.output?;
        let (surrounding, cursor, anchor) = self.surrounding(text);
        let r = output.cursor_rect;
        Some(Field {
            cursor_rect: [r.min.x as i32, r.min.y as i32, r.width().ceil() as i32, r.height().ceil() as i32],
            surrounding,
            cursor,
            anchor,
            password: output.purpose == egui::IMEPurpose::Password,
            interrupt: output.should_interrupt_composition,
        })
    }

    /// Turn a step of the input method into events of egui. Returns false if there is nothing to do.
    pub fn apply(&mut self, step: Step, text: &str, events: &mut Vec<Event>) -> bool {
        let preedit = step.preedit.filter(|p| !p.0.is_empty());
        if self.preedit.is_empty() && preedit.is_none() && step.commit.is_none() && step.delete == (0, 0) {
            return false;
        }
        let preedit_event = |text: String, range| Event::Ime(ImeEvent::Preedit { text, active_range_chars: range });
        if step.delete != (0, 0) {
            let (around, cursor, _) = self.surrounding(text);
            let from = cursor.saturating_sub(step.delete.0 as usize);
            let to = (cursor + step.delete.1 as usize).min(around.len());
            // Lengths that cut a character in half are wrong, so leave the text alone.
            if let (Some(before), Some(after)) = (around.get(from..cursor), around.get(cursor..to)) {
                if !self.preedit.is_empty() {
                    events.push(preedit_event(String::new(), None));
                }
                events.push(Event::Ime(ImeEvent::DeleteSurrounding {
                    before_chars: before.chars().count(),
                    after_chars: after.chars().count(),
                }));
                self.preedit.clear();
            }
        }
        if let Some(commit) = step.commit {
            // A commit replaces the preedit text.
            events.push(Event::Ime(ImeEvent::Commit(commit)));
            self.preedit.clear();
        }
        match preedit {
            Some((new, begin, end)) => {
                let chars = |at: i32| new.get(..usize::try_from(at).ok()?).map(|s| s.chars().count());
                let range = chars(begin).zip(chars(end)).map(|(a, b)| a..b);
                self.preedit = new.clone();
                events.push(preedit_event(new, range));
            }
            None if !self.preedit.is_empty() => {
                self.preedit.clear();
                events.push(preedit_event(String::new(), None));
            }
            None => {}
        }
        true
    }
}
