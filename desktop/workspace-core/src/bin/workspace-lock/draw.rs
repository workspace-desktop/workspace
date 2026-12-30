use super::{auth::User, packs};
use image::metadata::Orientation;
use image::{imageops::FilterType, DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use std::{
    ffi::CStr,
    fs::OpenOptions,
    io::BufReader,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LinearGradient, Paint, Path as SkiaPath,
    PathBuilder, Pattern, PixmapMut, PixmapRef, Point, Rect, SpreadMode, Transform,
};
use workspace_core::{shellcfg, text::TextRenderer};

pub const PANEL: (i32, i32) = (400, 460);
pub const BYTES: usize = PANEL.0 as usize * PANEL.1 as usize * 4;
const BG_MAX_SIDE: u32 = 160;

pub fn background_buffer_size(w: u32, h: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= BG_MAX_SIDE {
        return (w.max(1), h.max(1));
    }
    let bw = ((u64::from(w) * u64::from(BG_MAX_SIDE) + u64::from(longest) / 2) / u64::from(longest))
        .max(1) as u32;
    let bh = ((u64::from(h) * u64::from(BG_MAX_SIDE) + u64::from(longest) / 2) / u64::from(longest))
        .max(1) as u32;
    (bw, bh)
}

/// The desktop without a picture, `PLAIN_CSS` in workspace-theme/wallpapers.js, as
/// see-through over the dark ground as a picture is.
fn plain_desktop(accent: Color) -> Vec<GradientStop> {
    let shade = |by: f32| {
        Color::from_rgba(
            accent.red() * by,
            accent.green() * by,
            accent.blue() * by,
            0.64,
        )
        .unwrap_or(Color::TRANSPARENT)
    };
    vec![
        GradientStop::new(0., shade(1.)),
        GradientStop::new(1., shade(0.4)),
    ]
}

pub struct Ui {
    text: TextRenderer,
    wallpaper: serde_json::Value,
    blurred_wall: Option<(PathBuf, image::RgbaImage)>,
    avatar: Option<image::RgbaImage>,
    initials: String,
    initials_color: [u8; 3],
    avatar_path: Option<SkiaPath>,
    input_outer_path: Option<SkiaPath>,
    input_inner_path: Option<SkiaPath>,
    accent: Color,
}

pub fn next_minute() -> Duration {
    Duration::from_secs(
        60 - SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            % 60,
    )
}

fn clock(format: &CStr) -> String {
    let mut time = std::mem::MaybeUninit::uninit();
    let mut buf = [0u8; 100];
    // SAFETY: localtime_r writes one tm and strftime gets the buffer length.
    unsafe {
        if libc::localtime_r(&libc::time(std::ptr::null_mut()), time.as_mut_ptr()).is_null() {
            return String::new();
        }
        let n = libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            format.as_ptr(),
            time.as_ptr(),
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The picture in a file, and how to turn it the way up the camera held it. Scale it down
/// before that: turning a large one takes as much memory again.
fn read_image(path: &Path) -> Option<(DynamicImage, Orientation)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 40 * 1024 * 1024 {
        return None;
    }
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits.clone());
    let jpeg = reader.format() == Some(ImageFormat::Jpeg);
    let mut decoder = reader.into_decoder().ok()?;
    // The rest is what `ImageReader::decode` does.
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    // Cameras write JPEG. A WebP can claim a note of 4 GB, which the limits do not cover.
    let turn = jpeg.then(|| decoder.orientation().ok()).flatten();
    let turn = turn.unwrap_or(Orientation::NoTransforms);
    Some((DynamicImage::from_decoder(decoder).ok()?, turn))
}

fn wallpaper(wp: &serde_json::Value, output: &str) -> Option<PathBuf> {
    let theme = wp["theme"]
        .as_str()
        .filter(|v| matches!(*v, "dark" | "light"))
        .unwrap_or(if std::env::var_os("WORKSPACE_LOCK_DARK").is_some() {
            "dark"
        } else {
            "light"
        });
    let pick = |entry: &serde_json::Value| {
        [entry, &entry[theme], &entry["light"], &entry["dark"]]
            .into_iter()
            .find_map(|s| s.as_str().filter(|s| !s.is_empty()).map(PathBuf::from))
    };
    let expand = |path: PathBuf| match path.strip_prefix("~/") {
        Ok(p) => home().map(|dir| dir.join(p)),
        Err(_) => path.is_absolute().then_some(path),
    };
    // The same steps as in workspace-wallpaper/wallpaper.js, so both show one picture.
    let ws = std::env::var("WORKSPACE_LOCK_WORKSPACE").unwrap_or_default();
    let own = |scope: &serde_json::Value| {
        pick(&scope["outputs"][output]).or_else(|| pick(&scope["default"]))
    };
    if let Some(path) = own(&wp["workspaces"][ws]) {
        return expand(path);
    }
    let any = pick(&wp["default"]).is_some()
        || wp["outputs"]
            .as_object()
            .is_some_and(|all| all.values().any(|entry| pick(entry).is_some()));
    if wp["source"] == "image" || (wp["source"] != "folder" && any) {
        return own(wp).and_then(expand);
    }
    let pictures = packs::pictures_folder()?;
    let folder = |theme: &str| {
        let chosen = wp["folder"][theme].as_str().filter(|s| !s.is_empty());
        chosen
            .and_then(|s| expand(s.into()))
            .unwrap_or_else(|| packs::default_folder(&pictures, theme))
    };
    let own = packs::pictures_in_use([folder(theme), folder("light")]);
    if own.is_empty() {
        return packs::unpicked(wp, &packs::Places::of_user(pictures.clone()), theme);
    }
    own.into_iter()
        .find(|path| packs::has_type(path, &["jpg", "jpeg", "png", "webp"]))
}

impl Ui {
    pub fn new(user: &User) -> Self {
        let doc = match shellcfg::read_doc() {
            shellcfg::ConfigDoc::Parsed(d) => d,
            _ => serde_json::Value::Null,
        };
        let [r, g, b] = workspace_core::accent::parse(Some(&doc));
        let avatar = read_image(&Path::new("/var/lib/AccountsService/icons").join(user.login()))
            .or_else(|| read_image(&home()?.join(".face")))
            .map(|(img, turn)| {
                let mut small = img.resize_to_fill(94, 94, FilterType::Triangle);
                small.apply_orientation(turn);
                small.into_rgba8()
            });
        let accent = Color::from_rgba(r, g, b, 1.0).unwrap_or(Color::WHITE);
        let initials = user
            .display
            .split_whitespace()
            .take(2)
            .filter_map(|s| s.chars().next())
            .collect::<String>()
            .to_uppercase();
        let initials_color = if workspace_core::accent::wants_dark_text([
            accent.red(),
            accent.green(),
            accent.blue(),
        ]) {
            [24; 3]
        } else {
            [255; 3]
        };
        Self {
            text: TextRenderer::new_single_sans(),
            avatar,
            initials,
            initials_color,
            avatar_path: PathBuilder::from_circle(200., 233., 47.),
            input_outer_path: rounded_box_path(0.),
            input_inner_path: rounded_box_path(2.5),
            accent,
            wallpaper: doc["wallpaper"].clone(),
            blurred_wall: None,
        }
    }

    fn blurred_wallpaper(&mut self, name: &str) -> Option<&image::RgbaImage> {
        let path = wallpaper(&self.wallpaper, name)?;
        if self.blurred_wall.as_ref().is_some_and(|(p, _)| p == &path) {
            return self.blurred_wall.as_ref().map(|(_, img)| img);
        }
        let (image, turn) = read_image(&path)?;
        let mut small = DynamicImage::ImageRgba8(fast_thumbnail_rgba(&image, 152, 152));
        // Free the full-resolution decoded wallpaper immediately and return
        // freed heap pages to the OS before allocating anything else.
        drop(image);
        // SAFETY: malloc_trim(0) is a glibc advisory call that returns free heap pages.
        unsafe {
            libc::malloc_trim(0);
        }
        small.apply_orientation(turn);
        let mut rgba = image::imageops::blur(&small, 5.5);
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
        self.blurred_wall = Some((path, rgba));
        self.blurred_wall.as_ref().map(|(_, img)| img)
    }

    pub fn background(&mut self, bytes: &mut [u8], w: u32, h: u32, name: &str) {
        let Some(mut map) = PixmapMut::from_bytes(bytes, w, h) else {
            return;
        };
        let Some(rect) = Rect::from_xywh(0., 0., w as f32, h as f32) else {
            return;
        };
        let mut paint = Paint::default();
        map.fill(Color::from_rgba8(16, 20, 33, 255));
        let accent = self.accent;
        if let Some(rgba) = self.blurred_wallpaper(name) {
            if let Some(pix) = PixmapRef::from_bytes(rgba, rgba.width(), rgba.height()) {
                let scale = (w as f32 / pix.width() as f32).max(h as f32 / pix.height() as f32);
                let transform = Transform::from_scale(scale, scale).post_translate(
                    (w as f32 - scale * pix.width() as f32) / 2.,
                    (h as f32 - scale * pix.height() as f32) / 2.,
                );
                paint.shader = Pattern::new(
                    pix,
                    SpreadMode::Pad,
                    FilterQuality::Bilinear,
                    0.64,
                    transform,
                );
                map.fill_rect(rect, &paint, Transform::identity(), None);
            }
        } else if let Some(shader) = LinearGradient::new(
            Point::from_xy(0., 0.),
            Point::from_xy(0., h as f32),
            plain_desktop(accent),
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            paint.shader = shader;
            map.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }

    fn label(&mut self, map: &mut PixmapMut<'_>, s: &str, y: i32, size: f32, color: [u8; 3]) {
        let h = (size * 1.5).ceil() as i32;
        self.text.rasterize_onto(
            s,
            map.data_mut(),
            PANEL.0,
            PANEL.1,
            y - h / 2,
            PANEL.0,
            h,
            size,
            color,
            true,
        );
    }

    pub fn panel(&mut self, bytes: &mut [u8], user: &User, count: usize, status: &str) {
        let Some(mut map) = PixmapMut::from_bytes(bytes, PANEL.0 as u32, PANEL.1 as u32) else {
            return;
        };
        map.fill(Color::TRANSPARENT);
        self.label(&mut map, &clock(c"%H:%M"), 60, 82., [255; 3]);
        self.label(&mut map, &clock(c"%A, %B %-d"), 125, 19., [245; 3]);
        let mut paint = Paint::default();
        if let Some(path) = &self.avatar_path {
            if let Some(pix) = self
                .avatar
                .as_ref()
                .and_then(|img| PixmapRef::from_bytes(img, 94, 94))
            {
                paint.shader = Pattern::new(
                    pix,
                    SpreadMode::Pad,
                    FilterQuality::Bilinear,
                    1.,
                    Transform::from_translate(153., 186.),
                );
            } else {
                paint.set_color(self.accent);
            }
            map.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        if self.avatar.is_none() {
            let initials = self.initials.clone();
            let color = self.initials_color;
            self.label(&mut map, &initials, 232, 36., color);
        }
        self.label(&mut map, &user.display, 311, 23., [255; 3]);
        for (path, color) in [
            (&self.input_outer_path, self.accent),
            (&self.input_inner_path, Color::from_rgba8(23, 24, 33, 240)),
        ] {
            if let Some(path) = path {
                let mut fill = Paint::default();
                fill.set_color(color);
                map.fill_path(path, &fill, FillRule::Winding, Transform::identity(), None);
            }
        }
        if count == 0 {
            self.label(&mut map, "Password", 372, 16., [205; 3]);
        } else {
            let dots = "•".repeat(count.min(24));
            self.label(&mut map, &dots, 372, 19., [255; 3]);
        }
        if status.contains('\n') {
            for (i, line) in status.lines().enumerate() {
                self.label(&mut map, line, 410 + 19 * i as i32, 14., [249; 3]);
            }
        } else {
            self.label(&mut map, status, 423, 15., [249; 3]);
        }
    }
}

fn rounded_box_path(inset: f32) -> Option<SkiaPath> {
    let mut path = PathBuilder::new();
    let (left, right, top, bottom, r) = (
        52. + inset,
        348. - inset,
        348. + inset,
        396. - inset,
        14. - inset,
    );
    path.move_to(left + r, top);
    path.line_to(right - r, top);
    path.quad_to(right, top, right, top + r);
    path.line_to(right, bottom - r);
    path.quad_to(right, bottom, right - r, bottom);
    path.line_to(left + r, bottom);
    path.quad_to(left, bottom, left, bottom - r);
    path.line_to(left, top + r);
    path.quad_to(left, top, left + r, top);
    path.close();
    path.finish()
}

/// Downsample RGB/RGBA directly from raw slices into an opaque RGBA thumbnail
/// before Gaussian blur, avoiding per-pixel generic dispatch over 4K+ images.
fn fast_thumbnail_rgba(image: &DynamicImage, max_w: u32, max_h: u32) -> image::RgbaImage {
    let (src_w, src_h) = (image.width(), image.height());
    let (raw, bpp): (&[u8], usize) = match image {
        DynamicImage::ImageRgb8(buf) => (buf.as_raw(), 3),
        DynamicImage::ImageRgba8(buf) => (buf.as_raw(), 4),
        _ => return image.thumbnail(max_w, max_h).into_rgba8(),
    };
    if src_w == 0 || src_h == 0 || (src_w <= max_w && src_h <= max_h) {
        return image.thumbnail(max_w, max_h).into_rgba8();
    }
    let ratio = (f64::from(max_w) / f64::from(src_w)).min(f64::from(max_h) / f64::from(src_h));
    let dst_w = (f64::from(src_w) * ratio).round().max(1.0) as u32;
    let dst_h = (f64::from(src_h) * ratio).round().max(1.0) as u32;
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    let stride = src_w as usize * bpp;
    for dy in 0..dst_h {
        let y0 = (u64::from(dy) * u64::from(src_h) / u64::from(dst_h)) as usize;
        let y1 = (((u64::from(dy + 1) * u64::from(src_h) / u64::from(dst_h)) as usize).max(y0 + 1))
            .min(src_h as usize);
        let y_step = ((y1 - y0) / 4).max(1);
        for dx in 0..dst_w {
            let x0 = (u64::from(dx) * u64::from(src_w) / u64::from(dst_w)) as usize;
            let x1 = (((u64::from(dx + 1) * u64::from(src_w) / u64::from(dst_w)) as usize)
                .max(x0 + 1))
            .min(src_w as usize);
            let x_step = ((x1 - x0) / 4).max(1);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let mut y = y0;
            while y < y1 {
                let row = y * stride;
                let mut x = x0;
                while x < x1 {
                    let i = row + x * bpp;
                    r += u32::from(raw[i]);
                    g += u32::from(raw[i + 1]);
                    b += u32::from(raw[i + 2]);
                    n += 1;
                    x += x_step;
                }
                y += y_step;
            }
            let o = ((dy * dst_w + dx) * 4) as usize;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
            out[o + 3] = 255;
        }
    }
    image::RgbaImage::from_raw(dst_w, dst_h, out).expect("exact thumbnail buffer size")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_buffer_preserves_aspect_and_caps_memory() {
        assert_eq!(background_buffer_size(1920, 1080), (160, 90));
        assert_eq!(background_buffer_size(3840, 2160), (160, 90));
        assert_eq!(background_buffer_size(1440, 2560), (90, 160));
        assert_eq!(background_buffer_size(100, 80), (100, 80));
        assert_eq!(background_buffer_size(1, 4000), (1, 160));
    }

    /// A camera held upright stores the picture on its side and notes that.
    #[test]
    fn a_picture_comes_with_the_way_to_turn_it() {
        use image::codecs::{jpeg::JpegEncoder, webp::WebPEncoder};
        use image::ImageEncoder;
        fn store(mut encoder: impl ImageEncoder, note: u8) {
            // One entry: tag 0x0112, a short.
            let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            exif.extend([note, 0, 0, 0, 0, 0, 0, 0]);
            encoder.set_exif_metadata(exif).unwrap();
            let picture = image::RgbImage::new(64, 32);
            encoder
                .write_image(&picture, 64, 32, image::ExtendedColorType::Rgb8)
                .unwrap();
        }
        let name = format!("workspace-lock-picture-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let file = || std::fs::File::create(&path).unwrap();
        let turn = || {
            let (picture, turn) = read_image(&path).unwrap();
            assert_eq!((picture.width(), picture.height()), (64, 32));
            turn
        };
        store(JpegEncoder::new(file()), 1);
        assert_eq!(turn(), Orientation::NoTransforms);
        store(JpegEncoder::new(file()), 6);
        assert_eq!(turn(), Orientation::Rotate90);
        // Not read, see `read_image`.
        store(WebPEncoder::new_lossless(file()), 6);
        assert_eq!(turn(), Orientation::NoTransforms);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn fast_thumbnail_matches_blurred_reference() {
        let mut src = image::RgbImage::new(640, 360);
        for (x, y, px) in src.enumerate_pixels_mut() {
            *px = image::Rgb([
                ((x * 255) / 640) as u8,
                ((y * 255) / 360) as u8,
                (((x + y) * 255) / 1000) as u8,
            ]);
        }
        let dyn_img = DynamicImage::ImageRgb8(src);
        let ref_blur = dyn_img.thumbnail(152, 152).blur(5.5).into_rgba8();
        let fast_blur = image::imageops::blur(&fast_thumbnail_rgba(&dyn_img, 152, 152), 5.5);
        assert_eq!(ref_blur.dimensions(), fast_blur.dimensions());
        let max_diff = ref_blur
            .as_raw()
            .iter()
            .zip(fast_blur.as_raw())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(max_diff <= 2, "blurred thumbnail differed by {max_diff}");
    }
}
