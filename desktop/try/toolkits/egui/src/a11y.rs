//! Screen readers: one AccessKit adapter for each surface. egui builds the tree, `accesskit_unix`
//! puts it on the accessibility bus. Its handlers run on another thread, so they only send
//! messages to the loop.

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate};
use accesskit_unix::Adapter;
use try_shell::{Surf, Wake};

pub enum Msg {
    /// A screen reader is there and wants a tree.
    On,
    Off,
    Action(ActionRequest),
}

#[derive(Clone)]
struct Handler {
    surf: Surf,
    wake: Wake<Msg>,
}

impl ActivationHandler for Handler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let _ = self.wake.send((self.surf, Msg::On));
        None // egui gives the whole tree with the next frame
    }
}

impl ActionHandler for Handler {
    fn do_action(&mut self, request: ActionRequest) {
        let _ = self.wake.send((self.surf, Msg::Action(request)));
    }
}

impl DeactivationHandler for Handler {
    fn deactivate_accessibility(&mut self) {
        let _ = self.wake.send((self.surf, Msg::Off));
    }
}

pub struct Adapters {
    wake: Wake<Msg>,
    each: [Option<Adapter>; 3],
    focused: [bool; 3],
}

impl Adapters {
    pub fn new(wake: Wake<Msg>) -> Self {
        Self { wake, each: Default::default(), focused: [false; 3] }
    }

    /// Make the adapter of a surface, if it has none yet. Call before each frame.
    pub fn open(&mut self, s: Surf) {
        let i = s as usize;
        if self.each[i].is_none() {
            let h = Handler { surf: s, wake: self.wake.clone() };
            let mut adapter = Adapter::new(h.clone(), h.clone(), h);
            adapter.update_window_focus_state(self.focused[i]);
            self.each[i] = Some(adapter);
        }
    }

    pub fn close(&mut self, s: Surf) {
        self.each[s as usize] = None;
        self.focused[s as usize] = false;
    }

    pub fn focus(&mut self, s: Surf, focused: bool) {
        self.focused[s as usize] = focused;
        if let Some(adapter) = &mut self.each[s as usize] {
            adapter.update_window_focus_state(focused);
        }
    }

    pub fn update(&mut self, s: Surf, tree: Option<TreeUpdate>) {
        if let (Some(adapter), Some(tree)) = (&mut self.each[s as usize], tree) {
            adapter.update_if_active(|| tree);
        }
    }
}
