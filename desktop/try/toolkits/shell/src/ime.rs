//! Input methods through zwp_text_input_v3. The compositor passes on what an input method writes,
//! and we tell it about the text field: its text, the cursor and where the cursor is on screen, so
//! that the candidate window can be next to it.

use crate::{App, Ev, State, Surf};
use sctk::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use smithay_client_toolkit as sctk;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle};

/// What the text field looks like now.
#[derive(Clone, PartialEq)]
pub struct Field {
    /// The cursor in surface coordinates: x, y, width, height.
    pub cursor_rect: [i32; 4],
    /// The text without the preedit text.
    pub surrounding: String,
    /// Byte offsets into `surrounding`.
    pub cursor: usize,
    pub anchor: usize,
    pub password: bool,
    /// The user did something that ends the composition, such as a click elsewhere.
    pub interrupt: bool,
}

/// One step of the input method, to be applied in the order of the fields.
#[derive(Default)]
pub struct Step {
    /// Bytes to delete before and after the cursor.
    pub delete: (u32, u32),
    pub commit: Option<String>,
    /// The new preedit text and the cursor in it, in bytes. A negative cursor is hidden.
    pub preedit: Option<(String, i32, i32)>,
}

#[derive(Default)]
pub struct Ime {
    manager: Option<ZwpTextInputManagerV3>,
    input: Option<ZwpTextInputV3>,
    /// The surface that has the text input focus.
    pub focus: Option<Surf>,
    pending: Step,
    sent: Option<Field>,
    /// The next state was changed by the input method.
    by_input_method: bool,
}

impl Ime {
    pub fn bind<A: App>(globals: &GlobalList, qh: &QueueHandle<State<A>>) -> Self {
        Self { manager: globals.bind(qh, 1..=1, ()).ok(), ..Default::default() }
    }

    pub fn seat<A: App>(&mut self, seat: &WlSeat, qh: &QueueHandle<State<A>>) {
        if let (None, Some(manager)) = (&self.input, &self.manager) {
            self.input = Some(manager.get_text_input(seat, qh, ()));
        }
    }

    /// Send the state of the field to the compositor, if it differs from what it has.
    pub fn update(&mut self, field: Option<Field>) {
        let (Some(input), Some(_)) = (&self.input, self.focus) else { return };
        if self.sent.is_some() != field.is_some() {
            eprintln!("ime_{}", if field.is_some() { "enable" } else { "disable" });
        }
        if self.sent == field {
            return;
        }
        match &field {
            Some(field) => {
                if field.interrupt && self.sent.is_some() {
                    input.disable();
                    input.commit();
                    self.sent = None;
                }
                if self.sent.is_none() {
                    input.enable();
                }
                let (cursor, anchor) = (field.cursor as i32, field.anchor as i32);
                // The protocol allows 4000 bytes.
                if field.surrounding.len() <= 4000 {
                    input.set_surrounding_text(field.surrounding.clone(), cursor, anchor);
                }
                input.set_text_change_cause(if std::mem::take(&mut self.by_input_method) {
                    ChangeCause::InputMethod
                } else {
                    ChangeCause::Other
                });
                let (hint, purpose) = if field.password {
                    (ContentHint::SensitiveData | ContentHint::HiddenText, ContentPurpose::Password)
                } else {
                    (ContentHint::None, ContentPurpose::Normal)
                };
                input.set_content_type(hint, purpose);
                let [x, y, w, h] = field.cursor_rect;
                input.set_cursor_rectangle(x, y, w, h);
            }
            None => input.disable(),
        }
        input.commit();
        self.sent = field;
    }
}

impl<A: App> Dispatch<ZwpTextInputV3, ()> for State<A> {
    fn event(state: &mut Self, input: &ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        use zwp_text_input_v3::Event;
        match event {
            Event::Enter { surface } => {
                state.ime.focus = state.which(&surface);
                eprintln!("ime_enter surf={:?}", state.ime.focus.map(|s| s as usize));
                if let Some(s) = state.ime_target() {
                    // Right away: a frame may not be drawn for a while.
                    state.send_field(s);
                    state.slots[s as usize].dirty = true;
                }
            }
            Event::Leave { .. } => {
                eprintln!("ime_leave");
                // The composition is over.
                if let Some(s) = state.ime_target() {
                    state.handle(qh, s, Ev::Ime(Step::default()), 0);
                }
                if state.ime.sent.take().is_some() {
                    input.disable();
                    input.commit();
                }
                state.ime.focus = None;
            }
            Event::PreeditString { text, cursor_begin, cursor_end } => {
                state.ime.pending.preedit = text.map(|t| (t, cursor_begin, cursor_end));
            }
            Event::CommitString { text } => state.ime.pending.commit = text,
            Event::DeleteSurroundingText { before_length, after_length } => {
                state.ime.pending.delete = (before_length, after_length);
            }
            Event::Done { .. } => {
                let step = std::mem::take(&mut state.ime.pending);
                state.ime.by_input_method = true;
                if let Some(s) = state.ime_target() {
                    state.handle(qh, s, Ev::Ime(step), 0);
                }
            }
            _ => {}
        }
    }
}

impl<A: App> Dispatch<ZwpTextInputManagerV3, ()> for State<A> {
    fn event(_: &mut Self, _: &ZwpTextInputManagerV3, _: <ZwpTextInputManagerV3 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
