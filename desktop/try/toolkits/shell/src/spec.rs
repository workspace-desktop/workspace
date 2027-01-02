//! What every test program shows. The GPUI and iced programs include this file too.

use std::time::Instant;

pub const BAR_H: u32 = 40;
pub const POPUP: (u32, u32) = (360, 480);
pub const RADIUS: f32 = 12.0;
pub const ICONS: [&str; 12] = [
    "org.gnome.Calculator", "firefox", "org.gnome.Console", "org.gnome.DiskUtility", "blender",
    "kdenlive", "mpv", "nemo", "btop", "filezilla", "nvtop", "elisa",
];
pub const CELL: f32 = 32.0;
pub const GAP: f32 = 8.0;
pub const SMALL: f32 = 24.0;
pub const ANIM: f32 = 0.150;
pub const ROWS: usize = 200;
pub const ROW_H: f32 = 24.0;

pub fn icon_path(name: &str) -> String {
    format!("/usr/share/icons/hicolor/scalable/apps/{name}.svg")
}

pub fn row(i: usize) -> String {
    match i {
        0 => "مرحبا بالعالم".into(),
        1 => "שלום עולם".into(),
        2 => "日本語のテキスト".into(),
        _ => format!("Row {}", i + 1),
    }
}

/// Left edge of icon `i` in a bar of the given width.
pub fn icon_x(i: usize, width: f32) -> f32 {
    let all = 12.0 * CELL + 11.0 * GAP;
    ((width - all) / 2.0).floor() + i as f32 * (CELL + GAP)
}

/// The clock is at the right end: x and width.
pub fn clock(width: f32) -> (f32, f32) {
    (width - 72.0, 64.0)
}

pub fn clock_text() -> String {
    // SAFETY: both functions only write into the values that are passed.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

pub fn bench(name: &str) -> bool {
    std::env::var("BENCH").is_ok_and(|b| b == name)
}

pub fn log_start() {
    let t0: f64 = std::env::var("T0").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    eprintln!("first_frame_ms={:.1}", (now.unwrap().as_secs_f64() - t0) * 1000.0);
}

pub fn log_frame(start: Instant) {
    if std::env::var_os("BENCH").is_some() {
        eprintln!("frame_us={}", start.elapsed().as_micros());
    }
}

/// 0 to 1 for each icon, moved towards the one under the pointer.
#[derive(Default)]
pub struct Grow {
    pub t: [f32; 12],
    last: Option<Instant>,
    start: Option<Instant>,
}

impl Grow {
    /// Returns true while something still moves.
    pub fn step(&mut self, mut hover: Option<usize>) -> bool {
        let now = Instant::now();
        let start = *self.start.get_or_insert(now);
        if bench("anim") {
            hover = Some((start.elapsed().as_millis() / 150) as usize % 12);
        }
        // A first frame after a pause moves by one frame, not by the whole pause.
        let dt = self.last.map_or(0.0, |l| (now - l).as_secs_f32()).min(0.05);
        let mut moving = false;
        for (i, t) in self.t.iter_mut().enumerate() {
            let goal = f32::from(hover == Some(i));
            let d = (goal - *t).clamp(-dt / ANIM, dt / ANIM);
            *t += d;
            if (goal - *t).abs() > 0.001 {
                moving = true;
            }
        }
        self.last = moving.then_some(now);
        moving || bench("anim")
    }

    pub fn size(&self, i: usize) -> f32 {
        SMALL + (CELL - SMALL) * (1.0 - (1.0 - self.t[i]).powi(2))
    }
}

pub fn icon_at(x: f32, width: f32) -> Option<usize> {
    (0..12).find(|&i| (icon_x(i, width)..icon_x(i, width) + CELL).contains(&x))
}
