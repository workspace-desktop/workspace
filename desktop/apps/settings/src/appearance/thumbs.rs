//! Small pictures of the wallpapers, made on a thread of their own, one after the other, so that
//! even large ones need little memory at a time.

use image::{ImageReader, Limits};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use workspace_kit::egui::{ColorImage, Context, TextureHandle, TextureOptions};

/// Wide enough for a tile and the preview on a screen with text at 150%.
const SIDE: u32 = 480;

pub enum Thumb {
    Loading,
    Ready(TextureHandle),
    /// The file is missing or no picture.
    Broken,
}

pub struct Thumbs {
    wanted: Sender<String>,
    made: Receiver<(String, Option<ColorImage>)>,
    all: HashMap<String, Thumb>,
}

/// Decode a picture and make it small. `None` if it is no picture.
pub fn small(path: &str, side: u32) -> Option<image::RgbaImage> {
    // (a pipe or a device with the name of a picture would never end)
    if !std::fs::metadata(path).is_ok_and(|it| it.is_file() && it.len() < 100 << 20) {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(600 << 20);
    reader.limits(limits);
    let full = reader.decode().ok()?;
    let small = match full.width() > side || full.height() > side {
        true => full.thumbnail(side, side),
        false => full,
    };
    Some(small.into_rgba8())
}

impl Thumbs {
    pub fn new(ctx: &Context) -> Self {
        let (wanted, paths) = channel::<String>();
        let (to, made) = channel();
        let ctx = ctx.clone();
        // Without the thread, every tile stays empty, which the person can see.
        let _ = std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || {
                for path in paths {
                    let picture = small(&path, SIDE).map(|it| {
                        let size = [it.width() as usize, it.height() as usize];
                        ColorImage::from_rgba_unmultiplied(size, it.as_raw())
                    });
                    if to.send((path, picture)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        Self {
            wanted,
            made,
            all: HashMap::new(),
        }
    }

    /// Call it for what is drawn now, so that nothing is decoded while nobody can see it.
    pub fn get(&mut self, ctx: &Context, path: &str) -> &Thumb {
        while let Ok((path, picture)) = self.made.try_recv() {
            let thumb = match picture {
                Some(picture) => {
                    Thumb::Ready(ctx.load_texture(&path, picture, TextureOptions::LINEAR))
                }
                None => Thumb::Broken,
            };
            self.all.insert(path, thumb);
        }
        if !self.all.contains_key(path) {
            let _ = self.wanted.send(path.to_owned());
            self.all.insert(path.to_owned(), Thumb::Loading);
        }
        &self.all[path]
    }
}
