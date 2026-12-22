//! Correct a named point between slower model replies. Call on the worker
//! with two successive frames from the same feed.
use crate::{Frame, MS};
use voice_protocol::live::Point;

fn inside(f: &Frame, p: Point) -> bool {
    (0.0..f.width as f32).contains(&p.x) && (0.0..f.height as f32).contains(&p.y)
}

/// Values are relative to the crosshair. Only the caller decides whether
/// approaching or interacting with the target is appropriate.
pub struct Aim {
    pub look: Option<Point>,
    pub ahead: bool,
    pub centered: bool,
}

pub fn aim(frame: &Frame, target: Point) -> Option<Aim> {
    if !inside(frame, target) {
        return None;
    }
    let x = target.x / frame.width as f32 - 0.5;
    let y = target.y / frame.height as f32 - 0.5;
    Some(Aim {
        look: (x.abs() > 0.025 || y.abs() > 0.06).then(|| Point {
            x: (x * 310.).clamp(-80., 80.),
            y: (y * 170.).clamp(-60., 60.),
        }),
        ahead: x.abs() < 0.17,
        centered: x.abs() < 0.07 && y.abs() < 0.14,
    })
}

// A sparse 9 by 9 patch keeps the cost independent of picture size.
fn patch(f: &Frame, x: i32, y: i32, step: i32) -> Option<[u8; 81]> {
    let edge = 4 * step;
    if !(edge..f.width as i32 - edge).contains(&x) || !(edge..f.height as i32 - edge).contains(&y) {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let u = (x + (i as i32 % 9 - 4) * step) as usize;
        let v = (y + (i as i32 / 9 - 4) * step) as usize;
        let px = &f.bgra[(v * f.width + u) * 4..];
        ((px[0] as u16 + 2 * px[1] as u16 + px[2] as u16) / 4) as u8
    }))
}

/// Search around the predicted position after the last mouse movement.
/// Pass the original point as the prediction if the camera was still.
/// A lost, flat or ambiguous patch requires a new observation.
pub fn track(old: &Frame, new: &Frame, point: Point, predicted: Point) -> Option<Point> {
    if old.width != new.width
        || old.height != new.height
        || !(1..=120 * MS).contains(&new.at_ns.checked_sub(old.at_ns)?)
        || !inside(old, point)
        || !inside(new, predicted)
    {
        return None;
    }
    let step = old.width.div_ceil(160) as i32;
    let sample = patch(old, point.x as i32, point.y as i32, step)?;
    if sample.iter().max()? - sample.iter().min()? < 20 {
        return None;
    }
    let mut best = u32::MAX;
    let mut result = None;
    for dy in -10..=10 {
        for dx in -10..=10 {
            let x = predicted.x as i32 + dx * step;
            let y = predicted.y as i32 + dy * step;
            let Some(candidate) = patch(new, x, y, step) else {
                continue;
            };
            let cost: u32 = candidate
                .iter()
                .zip(sample)
                .map(|(a, b)| a.abs_diff(b) as u32)
                .sum();
            if cost < best {
                best = cost;
                result = Some(Point {
                    x: x as f32,
                    y: y as f32,
                });
            } else if cost == best {
                result = None;
            }
        }
    }
    result.filter(|_| best < 27 * 81)
}
