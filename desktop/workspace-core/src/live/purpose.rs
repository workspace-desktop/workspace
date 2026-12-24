//! Track the focused field and its surface-local cursor. Never
//! retain surrounding text. A client may have several windows, so hide its
//! whole tree while a sensitive field is active, including across focus loss.
use smithay::{
    desktop::Window,
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::{
            zwp_text_input_manager_v3::{
                Request as ManagerRequest, ZwpTextInputManagerV3 as Manager,
            },
            zwp_text_input_v3::{ContentHint, ContentPurpose, Request, ZwpTextInputV3 as Input},
        },
        wayland_server::{
            backend::ClientId, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch,
            DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
};

#[derive(Default)]
pub(crate) struct Fields {
    tracking: bool,
    focus: Option<WlSurface>,
    clients: Vec<Field>,
}
struct Field {
    input: Input,
    serial: u32,
    deferred: bool,
    next: Option<State>,
    current: State,
}

#[derive(Default, Clone, Copy, PartialEq)]
struct State {
    enabled: bool,
    secret: bool,
    terminal: bool,
    rect: Option<(i32, i32, i32, i32)>,
    selection: Option<(i32, i32)>,
}
pub(crate) trait HasFields {
    fn fields(&mut self) -> &mut Fields;
    fn field_changed(&mut self);
}

impl Fields {
    pub fn track(&mut self, live: bool) {
        if live && !self.tracking {
            for field in &mut self.clients {
                if std::mem::take(&mut field.deferred) {
                    field.input.done(field.serial);
                }
            }
        }
        self.tracking = live;
    }

    pub fn install<D: GlobalDispatch<Manager, ()> + 'static>(dh: &DisplayHandle) {
        dh.create_global::<D, Manager, _>(1, ());
    }
    pub fn focus(&mut self, focus: Option<&WlSurface>) {
        if self.focus.as_ref() == focus {
            return;
        }
        for field in &mut self.clients {
            if let Some(old) = self
                .focus
                .as_ref()
                .filter(|s| s.is_alive() && s.id().same_client_as(&field.input.id()))
            {
                field.input.leave(old);
            }
            field.deferred = false;
            field.next = None;
            field.current.enabled = false;
            field.current.rect = None;
            field.current.selection = None;
            if let Some(new) = focus.filter(|s| s.id().same_client_as(&field.input.id())) {
                field.input.enter(new);
            }
        }
        self.focus = focus.cloned();
    }
    /// Where the text cursor is, from the corner of the window's surface.
    pub(crate) fn cursor(&self, window: &Window) -> Option<crate::assistant::Rect> {
        let surface = window.toplevel()?.wl_surface();
        let (x, y, w, h) = self
            .clients
            .iter()
            .filter(|f| f.current.enabled && f.input.id().same_client_as(&surface.id()))
            .find_map(|f| f.current.rect)
            .filter(|_| self.focus.as_ref() == Some(&*surface))?;
        Some(crate::assistant::Rect::new(
            (x, y).into(),
            (w.clamp(0, 4096), h.clamp(0, 4096)).into(),
        ))
    }

    pub(crate) fn caret(
        &self,
        window: &Window,
        info: &voice_protocol::live::WindowInfo,
        origin: smithay::utils::Point<i32, smithay::utils::Logical>,
        scale: f64,
        size: (u32, u32),
    ) -> Option<voice_protocol::live::Area> {
        let surface = window.toplevel()?.wl_surface();
        if !info.focused || self.focus.as_ref()? != surface || self.sensitive(window) {
            return None;
        }
        let mut active = self
            .clients
            .iter()
            .filter(|f| f.current.enabled && f.input.id().same_client_as(&surface.id()));
        let state = active.next()?.current;
        if state.terminal {
            return None;
        }
        let (x, y, w, h) = state.rect?;
        if active.next().is_some() || w < 0 || h <= 0 || super::hands::terminal_app(&info.app) {
            return None;
        }
        // The rectangle is relative to the focused surface, including its
        // client-side decorations. Clip before converting to picture pixels.
        let x = (origin.x as f64 + x as f64) * scale;
        let y = (origin.y as f64 + y as f64) * scale;
        let right = (x + (w as f64 * scale).max(1.)).min(size.0 as f64);
        let bottom = (y + h as f64 * scale).min(size.1 as f64);
        let (x, y) = (x.max(0.), y.max(0.));
        (right > x && bottom > y).then_some(voice_protocol::live::Area {
            x: x as f32,
            y: y as f32,
            w: (right - x) as f32,
            h: (bottom - y) as f32,
        })
    }

    pub(crate) fn terminal(&self, window: &Window) -> bool {
        window.toplevel().is_some_and(|top| {
            self.clients.iter().any(|field| {
                field.current.enabled
                    && field.current.terminal
                    && top.wl_surface().id().same_client_as(&field.input.id())
            })
        })
    }
    pub fn sensitive(&self, window: &Window) -> bool {
        window.toplevel().is_some_and(|top| {
            self.clients.iter().any(|field| {
                field.current.secret && top.wl_surface().id().same_client_as(&field.input.id())
            })
        })
    }
}

impl<D: Dispatch<Manager, ()> + 'static> GlobalDispatch<Manager, (), D> for Fields {
    fn bind(
        _: &mut D,
        _: &DisplayHandle,
        _: &Client,
        new: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, D>,
    ) {
        init.init(new, ());
    }
}
impl<D: HasFields + Dispatch<Input, ()> + Dispatch<Manager, ()> + 'static> Dispatch<Manager, (), D>
    for Fields
{
    fn request(
        state: &mut D,
        _: &Client,
        manager: &Manager,
        request: ManagerRequest,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, D>,
    ) {
        if let ManagerRequest::GetTextInput { id, .. } = request {
            let fields = state.fields();
            // Every new_id must be initialized, even on a protocol error.
            let input = init.init(id, ());
            if fields
                .clients
                .iter()
                .filter(|f| f.input.id().same_client_as(&manager.id()))
                .count()
                >= 256
            {
                manager.post_error(0u32, "Too many text inputs");
                return;
            }
            if let Some(focus) = fields
                .focus
                .as_ref()
                .filter(|s| s.is_alive() && s.id().same_client_as(&manager.id()))
            {
                input.enter(focus);
            }
            fields.clients.push(Field {
                input,
                serial: 0,
                deferred: false,
                next: None,
                current: State::default(),
            });
        }
    }
}
impl<D: HasFields + Dispatch<Input, ()> + 'static> Dispatch<Input, (), D> for Fields {
    fn request(
        state: &mut D,
        _: &Client,
        input: &Input,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, D>,
    ) {
        let fields = state.fields();
        let Some(field) = fields.clients.iter_mut().find(|f| f.input == *input) else {
            return;
        };
        if matches!(request, Request::Commit) {
            field.serial = field.serial.wrapping_add(1);
        }
        if !fields
            .focus
            .as_ref()
            .is_some_and(|s| s.id().same_client_as(&input.id()))
        {
            return;
        }
        match request {
            Request::Enable => {
                field.next = Some(State {
                    enabled: true,
                    ..Default::default()
                })
            }
            Request::Disable => field.next = Some(State::default()),
            Request::SetSurroundingText { cursor, anchor, .. } => {
                // Chromium waits for this acknowledgement before it sends
                // the new cursor rectangle. Keep only the two offsets.
                field.next.get_or_insert(field.current).selection = Some((cursor, anchor));
            }
            Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                field.next.get_or_insert(field.current).rect = Some((x, y, width, height));
            }
            Request::SetContentType { hint, purpose } => {
                let next = field.next.get_or_insert(field.current);
                let purpose = purpose.into_result().ok();
                next.terminal = purpose == Some(ContentPurpose::Terminal);
                next.secret = hint.into_result().map_or(true, |h| {
                    h.intersects(ContentHint::HiddenText | ContentHint::SensitiveData)
                }) || purpose
                    .is_none_or(|p| matches!(p, ContentPurpose::Password | ContentPurpose::Pin));
            }
            Request::Commit => {
                if let Some(next) = field.next.take().filter(|next| *next != field.current) {
                    field.current = next;
                    // Some clients wait for done before reporting further
                    // cursor changes. Never echo an unchanged commit.
                    if fields.tracking {
                        input.done(field.serial);
                        state.field_changed();
                    } else {
                        field.deferred = true;
                    }
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut D, _: ClientId, input: &Input, _: &()) {
        let fields = state.fields();
        let changed = fields
            .clients
            .iter()
            .any(|f| f.input == *input && (f.current.enabled || f.current.secret));
        fields.clients.retain(|f| f.input != *input);
        if fields.tracking && changed {
            state.field_changed();
        }
    }
}
macro_rules! implement {
    ($ty:ty) => {
        smithay::reexports::wayland_server::delegate_global_dispatch!($ty: [smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3: ()] => crate::live::purpose::Fields);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3: ()] => crate::live::purpose::Fields);
        smithay::reexports::wayland_server::delegate_dispatch!($ty: [smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::ZwpTextInputV3: ()] => crate::live::purpose::Fields);
    }
}
pub(crate) use implement;
implement!(crate::WorkspaceCore);
impl HasFields for crate::WorkspaceCore {
    fn field_changed(&mut self) {
        self.live.metadata_changed();
    }
    fn fields(&mut self) -> &mut Fields {
        &mut self.live.fields
    }
}
