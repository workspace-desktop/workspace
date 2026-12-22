//! Frame-driven game pilot. Core owns all input. Run inference on a helper
//! worker and feed proposals through the task's normal approval and stop checks.
mod aim;
mod hud;
pub mod model;
pub mod pilot;
pub mod play;
mod sight;
use std::sync::Arc;
use voice_protocol::live::{Point, Step};

const MS: u64 = 1_000_000;

#[derive(Clone)]
pub struct Frame {
    pub id: u64,
    pub at_ns: u64,
    width: usize,
    height: usize,
    bgra: Arc<[u8]>,
}

impl Frame {
    pub fn new(
        id: u64,
        at_ns: u64,
        width: u32,
        height: u32,
        bgra: Arc<[u8]>,
    ) -> Result<Self, &'static str> {
        if !(1..=2560).contains(&width)
            || !(1..=2560).contains(&height)
            || bgra.len() != (width * height * 4) as usize
        {
            return Err("Invalid BGRA frame");
        }
        Ok(Self {
            id,
            at_ns,
            width: width as usize,
            height: height as usize,
            bgra,
        })
    }

    fn point(&self, [x, y]: [u16; 2]) -> Point {
        Point {
            x: (x as usize * self.width / 1000) as f32,
            y: (y as usize * self.height / 1000) as f32,
        }
    }
}

#[derive(Debug)]
pub struct Proposal {
    pub frame: u64,
    pub age_ns: u64,
    pub step: Option<Step>,
    pub refresh: bool,
    pub stopped: bool,
}

fn hold() -> Step {
    Step::Hold {
        keys: vec![],
        buttons: vec![],
        look: None,
        ms: 1,
    }
}

pub(crate) fn label(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 200 && !text.chars().any(char::is_control)
}
