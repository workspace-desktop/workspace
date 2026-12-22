//! Publish the session cursor to GTK on Workspace's Xwayland display.
//! Chromium on X11 asks GTK for the theme before it checks XCURSOR_THEME.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};
use x11rb::{
    connection::Connection,
    protocol::{render, xproto::*, Event},
    wrapper::ConnectionExt as _,
};

#[path = "../cursor/find.rs"]
mod find;

const XCURSOR_IMAGE: u32 = 0xfffd0002;

struct CursorFrame {
    width: u16,
    height: u16,
    xhot: u16,
    yhot: u16,
    delay: u32,
    pixels: Vec<u8>,
}

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn find_left_ptr(theme: &str) -> Option<PathBuf> {
    let lookup = |t: &find::CursorTheme| {
        let mut best: Option<(PathBuf, usize)> = None;
        for name in ["left_ptr", "default"] {
            if let Some((path, depth)) = t.load_icon_with_depth(name) {
                if depth == 0 {
                    return Some(path);
                }
                if best.as_ref().is_none_or(|(_, d)| depth < *d) {
                    best = Some((path, depth));
                }
            }
        }
        best.map(|(path, _)| path)
    };
    let primary = find::CursorTheme::load(theme);
    lookup(&primary).or_else(|| {
        (theme != "default")
            .then(|| find::CursorTheme::load("default"))
            .and_then(|fallback| lookup(&fallback))
    })
}

/// Read only the frames matching the closest nominal size to `target`.
fn read_cursor_frames(file: &mut (impl Read + Seek), target: u32) -> Option<Vec<CursorFrame>> {
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    let count = word(&header, 12);
    if &header[..4] != b"Xcur" || count > 4096 {
        return None;
    }
    file.seek(SeekFrom::Start(word(&header, 4).into())).ok()?;
    let mut toc = vec![0; count as usize * 12];
    file.read_exact(&mut toc).ok()?;
    let images = toc
        .chunks_exact(12)
        .filter(|e| word(e, 0) == XCURSOR_IMAGE && word(e, 4) > 0);
    // On a tie downsample the larger raster.
    let nominal = images
        .clone()
        .map(|e| word(e, 4))
        .min_by_key(|&n| (n.abs_diff(target), std::cmp::Reverse(n)))?;
    let mut frames = Vec::new();
    let mut bytes = 0usize;
    for entry in images.filter(|e| word(e, 4) == nominal).take(128) {
        file.seek(SeekFrom::Start(word(entry, 8).into())).ok()?;
        let mut chunk = [0; 36];
        file.read_exact(&mut chunk).ok()?;
        if word(&chunk, 0) != 36
            || word(&chunk, 4) != XCURSOR_IMAGE
            || word(&chunk, 8) != nominal
            || word(&chunk, 12) != 1
        {
            return None;
        }
        let (w, h, x, y) = (
            word(&chunk, 16),
            word(&chunk, 20),
            word(&chunk, 24),
            word(&chunk, 28),
        );
        if !(1..=512).contains(&w) || !(1..=512).contains(&h) || x > w || y > h {
            return None;
        }
        let len = (w * h * 4) as usize;
        if bytes + len > 2 * 1024 * 1024 {
            break;
        }
        let mut pixels = vec![0; len];
        file.read_exact(&mut pixels).ok()?;
        bytes += len;
        frames.push(CursorFrame {
            width: w as u16,
            height: h as u16,
            xhot: x as u16,
            yhot: y as u16,
            delay: word(&chunk, 32),
            pixels,
        });
    }
    (!frames.is_empty()).then_some(frames)
}

fn find_argb32_format(reply: &render::QueryPictFormatsReply) -> Option<render::Pictformat> {
    reply
        .formats
        .iter()
        .find(|f| {
            f.type_ == render::PictType::DIRECT
                && f.depth == 32
                && f.direct.red_shift == 16
                && f.direct.red_mask == 0xff
                && f.direct.green_shift == 8
                && f.direct.green_mask == 0xff
                && f.direct.blue_shift == 0
                && f.direct.blue_mask == 0xff
                && f.direct.alpha_shift == 24
                && f.direct.alpha_mask == 0xff
        })
        .map(|f| f.id)
}

fn set_root_cursor(
    conn: &impl Connection,
    root: Window,
    theme: &str,
    size: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    if conn
        .extension_information(render::X11_EXTENSION_NAME)?
        .is_none()
    {
        return Ok(());
    }
    let version = render::query_version(conn, 0, 8)?.reply()?;
    if version.major_version == 0 && version.minor_version < 5 {
        return Ok(());
    }
    let animated = version.major_version >= 1 || version.minor_version >= 8;
    let formats = render::query_pict_formats(conn)?.reply()?;
    let Some(pict_format) = find_argb32_format(&formats) else {
        return Ok(());
    };
    drop(formats);
    let Some(path) = find_left_ptr(theme) else {
        return Ok(());
    };
    let Ok(mut file) = File::open(path) else {
        return Ok(());
    };
    let Some(frames) = read_cursor_frames(&mut file, size) else {
        return Ok(());
    };
    let frames = if animated { &frames[..] } else { &frames[..1] };

    let mut storage: Option<(Pixmap, Gcontext, u16, u16)> = None;
    let mut elements = Vec::with_capacity(frames.len());
    for frame in frames {
        let (pixmap, gc) = match storage {
            Some((p, g, w, h)) if (w, h) == (frame.width, frame.height) => (p, g),
            _ => {
                let (p, g) = if let Some((p, g, _, _)) = storage {
                    conn.free_gc(g)?;
                    conn.free_pixmap(p)?;
                    (p, g)
                } else {
                    (conn.generate_id()?, conn.generate_id()?)
                };
                conn.create_pixmap(32, p, root, frame.width, frame.height)?;
                conn.create_gc(g, p, &CreateGCAux::new())?;
                storage = Some((p, g, frame.width, frame.height));
                (p, g)
            }
        };
        conn.put_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            gc,
            frame.width,
            frame.height,
            0,
            0,
            0,
            32,
            &frame.pixels,
        )?;
        let picture = conn.generate_id()?;
        render::create_picture(conn, picture, pixmap, pict_format, &Default::default())?;
        let cursor = conn.generate_id()?;
        render::create_cursor(conn, cursor, picture, frame.xhot, frame.yhot)?;
        render::free_picture(conn, picture)?;
        elements.push(render::Animcursorelt {
            cursor,
            delay: frame.delay,
        });
    }
    if let Some((p, g, _, _)) = storage {
        conn.free_gc(g)?;
        conn.free_pixmap(p)?;
    }

    let cursor = if elements.len() == 1 {
        elements[0].cursor
    } else {
        let anim = conn.generate_id()?;
        render::create_anim_cursor(conn, anim, &elements)?;
        for el in elements {
            conn.free_cursor(el.cursor)?;
        }
        anim
    };
    conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().cursor(cursor))?
        .check()?;
    conn.free_cursor(cursor)?;
    Ok(())
}

// Satellite 0.8 keeps its settings window up to date even after yielding
// the selection. Accept only its three scaling integers. If a desktop settings
// manager owns the selection, leave its property and ownership alone.
fn satellite_settings(bytes: &[u8]) -> bool {
    const KEYS: [&[u8]; 3] = [b"Xft/DPI", b"Gdk/WindowScalingFactor", b"Gdk/UnscaledDPI"];
    if bytes.len() < 12 || bytes[0] != 0 || bytes[8..12] != 3_u32.to_le_bytes() {
        return false;
    }
    let mut seen = 0u8;
    let mut rest = &bytes[12..];
    while seen != 0b111 {
        if rest.len() < 4 || rest[0] != 0 {
            return false;
        }
        let len = u16::from_le_bytes([rest[2], rest[3]]) as usize;
        let end = 4 + len.next_multiple_of(4) + 8;
        if rest.len() < end {
            return false;
        }
        let key = &rest[4..4 + len];
        let Some(index) = KEYS
            .iter()
            .enumerate()
            .find_map(|(i, k)| ((seen & (1 << i)) == 0 && *k == key).then_some(i))
        else {
            return false;
        };
        seen |= 1 << index;
        rest = &rest[end..];
    }
    rest.is_empty()
}

fn settings(mut bytes: Vec<u8>, theme: &str, size: u32) -> Vec<u8> {
    // Preserve satellite's serial and scale records. The two cursor settings
    // are constant for this session and have last-change serial zero.
    bytes[8] += 2;
    for (kind, key) in [(1, "Gtk/CursorThemeName"), (0, "Gtk/CursorThemeSize")] {
        bytes.extend([kind, 0]);
        bytes.extend((key.len() as u16).to_le_bytes());
        bytes.extend(key.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(4) + 4, 0); // last change serial
        if kind == 1 {
            bytes.extend((theme.len() as u32).to_le_bytes());
            bytes.extend(theme.as_bytes());
            bytes.resize(bytes.len().next_multiple_of(4), 0);
        } else {
            bytes.extend(size.to_le_bytes());
        }
    }
    bytes
}

fn trim_idle_heap() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint that returns free
    // pages above the top of the heap to the kernel before sleeping.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let theme = std::env::var("XCURSOR_THEME").unwrap_or_default();
    if theme.is_empty()
        || theme.len() > 255
        || theme.contains('/')
        || matches!(theme.as_str(), "." | "..")
    {
        return Ok(());
    }
    let size = std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| (8..=256).contains(n))
        .unwrap_or(24);
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let owner = conn.generate_id()?;
    let selection = conn
        .intern_atom(false, format!("_XSETTINGS_S{screen}").as_bytes())?
        .reply()?
        .atom;
    let property = conn
        .intern_atom(false, b"_XSETTINGS_SETTINGS")?
        .reply()?
        .atom;
    let manager = conn.intern_atom(false, b"MANAGER")?.reply()?.atom;
    conn.create_window(
        0,
        owner,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?
    .check()?;
    let source = conn.get_selection_owner(selection)?.reply()?.owner;
    if source != x11rb::NONE {
        conn.change_window_attributes(
            source,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
    }
    let publish = || -> Result<bool, Box<dyn std::error::Error>> {
        let bytes = if source == x11rb::NONE {
            vec![0; 12]
        } else {
            let reply = conn
                .get_property(false, source, property, property, 0, 64)?
                .reply()?;
            if reply.format != 8 || reply.bytes_after != 0 || !satellite_settings(&reply.value) {
                return Ok(false);
            }
            reply.value
        };
        conn.change_property8(
            PropMode::REPLACE,
            owner,
            property,
            property,
            &settings(bytes, &theme, size),
        )?
        .check()?;
        Ok(true)
    };
    if !publish()? {
        return Ok(());
    }
    // The property event gives us the server time for the manager announcement.
    let time = loop {
        if let Event::PropertyNotify(event) = conn.wait_for_event()? {
            if event.window == owner && event.atom == property {
                break event.time;
            }
        }
    };
    // Claim only if no other manager appeared while we read the property.
    conn.grab_server()?;
    if conn.get_selection_owner(selection)?.reply()?.owner != source {
        conn.ungrab_server()?.check()?;
        return Ok(());
    }
    conn.set_selection_owner(owner, selection, time)?;
    conn.ungrab_server()?;
    if conn.get_selection_owner(selection)?.reply()?.owner != owner {
        return Ok(());
    }
    let announcement = ClientMessageEvent::new(32, root, manager, [time, selection, owner, 0, 0]);
    conn.send_event(false, root, EventMask::STRUCTURE_NOTIFY, announcement)?
        .check()?;
    // GTK windows can inherit the root arrow that satellite loaded before
    // XSETTINGS was available. Leave explicit window cursors alone.
    let _ = set_root_cursor(&conn, root, &theme, size);
    // Refresh once after the handoff in case a scale change preceded our timestamp.
    while publish()? {
        trim_idle_heap();
        loop {
            match conn.wait_for_event()? {
                Event::SelectionClear(e) if e.selection == selection => return Ok(()),
                Event::DestroyNotify(e) if e.window == source => return Ok(()),
                Event::PropertyNotify(e) if e.window == source && e.atom == property => break,
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn satellite() -> Vec<u8> {
        let mut bytes = vec![0; 12];
        bytes[4] = 17;
        bytes[8] = 3;
        for (key, value) in [
            ("Gdk/WindowScalingFactor", 2_u32),
            ("Xft/DPI", 196608),
            ("Gdk/UnscaledDPI", 98304),
        ] {
            bytes.extend([0, 0, key.len() as u8, 0]);
            bytes.extend(key.as_bytes());
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes.extend(17_u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes
    }

    fn xcursor_fixture(sizes: &[(u32, u32)]) -> Vec<u8> {
        let mut out = b"Xcur".to_vec();
        let words =
            |v: &mut Vec<u8>, values: &[u32]| v.extend(values.iter().flat_map(|x| x.to_le_bytes()));
        words(&mut out, &[16, 0x10000, sizes.len() as u32]);
        let mut offset = 16 + 12 * sizes.len() as u32;
        for &(n, _) in sizes {
            words(&mut out, &[XCURSOR_IMAGE, n, offset]);
            offset += 36 + n * n * 4;
        }
        for &(n, delay) in sizes {
            words(
                &mut out,
                &[36, XCURSOR_IMAGE, n, 1, n, n, n / 4, n / 2, delay],
            );
            out.resize(out.len() + (n * n * 4) as usize, n as u8);
        }
        out
    }

    #[test]
    fn cursor_keys_preserve_scale_serial_and_padding() {
        let original = satellite();
        assert!(satellite_settings(&original));
        let out = settings(original.clone(), "White", 32);
        assert_eq!(&out[..8], &original[..8]);
        assert_eq!(&out[8..12], &5_u32.to_le_bytes());
        assert_eq!(&out[12..original.len()], &original[12..]);
        let cursor = &out[original.len()..];
        assert_eq!(&cursor[..4], &[1, 0, 19, 0]);
        assert_eq!(&cursor[4..24], b"Gtk/CursorThemeName\0");
        assert_eq!(&cursor[28..32], &5_u32.to_le_bytes());
        assert_eq!(&cursor[32..40], b"White\0\0\0");
        assert_eq!(&cursor[40..44], &[0, 0, 19, 0]);
        assert_eq!(&cursor[44..64], b"Gtk/CursorThemeSize\0");
        assert_eq!(&cursor[68..], &32_u32.to_le_bytes());
        assert!(!satellite_settings(&out));
    }

    #[test]
    fn unknown_or_truncated_properties_leave_the_manager_alone() {
        let data = satellite();
        for end in 0..data.len() {
            assert!(!satellite_settings(&data[..end]));
        }
        for index in [0, 8, 12, 14, 15, 16] {
            let mut bad = data.clone();
            bad[index] = 255;
            assert!(!satellite_settings(&bad));
        }
    }

    #[test]
    fn root_cursor_reader_picks_only_the_closest_size() {
        let data = xcursor_fixture(&[(16, 10), (24, 20), (32, 30), (48, 40)]);
        let frames = read_cursor_frames(&mut Cursor::new(&data), 24).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].width, frames[0].height), (24, 24));
        assert_eq!((frames[0].xhot, frames[0].yhot), (6, 12));
        assert_eq!(frames[0].pixels.len(), 24 * 24 * 4);

        // On a tie (30 between 28 and 32), prefer the larger raster.
        let tie = xcursor_fixture(&[(28, 10), (32, 10)]);
        let frames = read_cursor_frames(&mut Cursor::new(&tie), 30).unwrap();
        assert_eq!(frames[0].width, 32);

        // Reject corrupt header and truncated body.
        assert!(read_cursor_frames(&mut Cursor::new(b"nope"), 24).is_none());
        assert!(read_cursor_frames(&mut Cursor::new(&data[..data.len() - 1]), 48).is_none());
    }
}
