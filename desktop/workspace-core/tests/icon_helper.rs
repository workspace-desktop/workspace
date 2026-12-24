//! The icon helper process: the boundary between icon files and the Core.
//! These tests play the Core's part: they run the built Core binary as the
//! helper, as the icon worker does. Run them with `ulimit -c 0`.

use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use workspace_core::iconhelper::{
    decode_with, force_fd_walk, spawn_helper, Decoded, FdWalk, Kind, DEADLINE, HELPER_ARG,
};

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_workspace-core"))
}

fn png(px: u32) -> Vec<u8> {
    let mut p = resvg::tiny_skia::Pixmap::new(px, px).unwrap();
    p.fill(resvg::tiny_skia::Color::from_rgba8(200, 40, 40, 200));
    p.encode_png().unwrap()
}

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><defs><linearGradient id="g"><stop offset="0" stop-color="#e01b24"/><stop offset="1" stop-color="#3584e4"/></linearGradient></defs><circle cx="8" cy="8" r="7" fill="url(#g)"/></svg>"##;

/// How long a test waits for something that normally takes milliseconds. The
/// waits end as soon as it happens, so the bound only matters on failure; it
/// is long enough that a loaded CI runner does not miss it.
const PATIENCE: Duration = Duration::from_secs(30);

/// Run `decode` again while it answers Transient for want of a run that
/// counts, as told by `ran`, a few dozen times at most. A test that writes an
/// executable can lose the race with another test's fork: the child holds a
/// copy of the write fd until it execs, and exec of the file fails with
/// ETXTBSY meanwhile, which decode_with answers like any spawn failure.
fn retry_while_busy(
    mut decode: impl FnMut() -> Decoded,
    ran: impl Fn(&Decoded) -> bool,
) -> Decoded {
    let mut got = decode();
    for _ in 0..100 {
        if ran(&got) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        got = decode();
    }
    got
}

/// A normal icon comes back exactly as the in-process decoder draws it. This
/// checks the pixels, not the speed, so the decodes get [`PATIENCE`] instead
/// of the real deadline: a loaded runner can take longer than 1.5 s for the
/// largest PNG.
#[test]
fn normal_icons_match_the_in_process_decode() {
    for px in [16u16, 48, 144] {
        let here = workspace_core::icons::render_svg_here(SVG.as_bytes(), px).unwrap();
        assert_eq!(
            decode_with(exe(), Kind::Svg, SVG.as_bytes(), px, PATIENCE),
            Decoded::Pixels(here),
            "svg {px}"
        );
        let data = png(64);
        let here = workspace_core::icons::render_png_here(&data, px).unwrap();
        assert_eq!(
            decode_with(exe(), Kind::Png, &data, px, PATIENCE),
            Decoded::Pixels(here),
            "png {px}"
        );
    }
    // The largest PNG the caps allow fits the helper's address space.
    let largest = png(1024);
    let here = workspace_core::icons::render_png_here(&largest, 144).unwrap();
    assert_eq!(
        decode_with(exe(), Kind::Png, &largest, 144, PATIENCE),
        Decoded::Pixels(here),
        "1024 px png"
    );
    // A theme icon of this machine, when there is one.
    for file in [
        "/usr/share/icons/hicolor/scalable/apps/org.gnome.Calculator.svg",
        "/usr/share/icons/AdwaitaLegacy/48x48/legacy/system-file-manager.png",
    ] {
        let Ok(data) = std::fs::read(file) else {
            continue;
        };
        let kind = if file.ends_with(".png") {
            Kind::Png
        } else {
            Kind::Svg
        };
        let here = match kind {
            Kind::Png => workspace_core::icons::render_png_here(&data, 48),
            _ => workspace_core::icons::render_svg_here(&data, 48),
        };
        assert!(here.is_some(), "{file}");
        assert_eq!(
            decode_with(exe(), kind, &data, 48, PATIENCE).pixels(),
            here,
            "{file}"
        );
    }
}

/// Every hostile input the council found ends as a failed decode within the
/// deadline, and this process, playing the Core, carries on.
#[test]
fn hostile_inputs_fail_within_the_deadline() {
    let svg = |body: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">{body}</svg>"#
        )
    };
    let rects = |n: usize| "<rect width=\"1\" height=\"1\"/>".repeat(n);
    let mut chain = String::from(r#"<defs><g id="l0"><rect width="1" height="1"/></g>"#);
    for i in 1..=30 {
        let p = i - 1;
        chain.push_str(&format!(
            r##"<g id="l{i}"><use xlink:href="#l{p}"/><use href="#l{p}"/></g>"##
        ));
    }
    chain.push_str(r##"</defs><use href="#l30"/>"##);
    let inputs: Vec<(&str, String)> = vec![
        (
            "entity bomb",
            format!(
                r#"<!DOCTYPE svg [<!ENTITY b "{}"><!ENTITY a "{}">]><svg xmlns="http://www.w3.org/2000/svg"><text>{}</text></svg>"#,
                "x".repeat(64),
                "&b;".repeat(254),
                "&a;".repeat(16)
            ),
        ),
        (
            "deep nesting",
            svg(&format!("{}{}", "<g>".repeat(5_000), "</g>".repeat(5_000))),
        ),
        (
            "sheet clip-path cycle",
            svg(concat!(
                "<style>.a{clip-path:url(#b)} .b{clip-path:url(#c)} .c{clip-path:url(#a)}</style>",
                r#"<clipPath id="a"><rect class="a" width="9" height="9"/></clipPath>"#,
                r#"<clipPath id="b"><rect class="b" width="9" height="9"/></clipPath>"#,
                r#"<clipPath id="c"><rect class="c" width="9" height="9"/></clipPath>"#,
                r#"<rect class="a" width="16" height="16"/>"#,
            )),
        ),
        (
            "duplicate-id mask",
            svg(&format!(
                r##"<defs><mask id="m"/><mask id="m">{}</mask></defs>{}"##,
                rects(1000),
                r##"<rect mask="url(#m)" width="16" height="16"/>"##.repeat(300)
            )),
        ),
        (
            "namespaced id",
            svg(&format!(
                r##"<defs><mask xmlns:z="urn:z" z:id="decoy" id="m">{}</mask></defs>{}"##,
                rects(1000),
                r##"<rect mask="url(#m)" width="16" height="16"/>"##.repeat(300)
            )),
        ),
        (
            "1 MB of #",
            svg(&format!(r#"<g data-value="{}"/>"#, "#".repeat(1_000_000))),
        ),
        ("<use> doubling chain", svg(&chain)),
        (
            "<use> fan-out",
            svg(&format!(
                r##"<defs><g id="big">{}</g></defs>{}"##,
                rects(1000),
                r##"<use href="#big  "/>"##.repeat(100)
            )),
        ),
    ];
    for (name, text) in &inputs {
        let t = Instant::now();
        assert_eq!(
            decode_with(exe(), Kind::Svg, text.as_bytes(), 48, DEADLINE),
            Decoded::Failed,
            "{name}"
        );
        assert!(
            t.elapsed() < DEADLINE + Duration::from_millis(500),
            "{name}: {:?}",
            t.elapsed()
        );
    }
}

/// Without the guard the decoders themselves fail on these: a stack overflow,
/// and an entity expansion that runs out of address space or time. Each takes
/// the helper down and nothing else: the boundary holds where the guard would
/// have missed. Debug builds only: release helpers have no unguarded mode.
#[test]
#[cfg(debug_assertions)]
fn decoder_crashes_stay_in_the_helper() {
    let svg = |body: &str| {
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">{body}</svg>"#)
    };
    let cases = [
        (
            "stack overflow",
            svg(&format!(
                "{}{}",
                "<g>".repeat(200_000),
                "</g>".repeat(200_000)
            )),
        ),
        (
            "entity expansion (out of memory or out of time)",
            format!(
                r#"<!DOCTYPE svg [<!ENTITY b "{}"><!ENTITY a "{}">]><svg xmlns="http://www.w3.org/2000/svg"><text>{}</text></svg>"#,
                "x".repeat(4096),
                "&b;".repeat(254),
                "&a;".repeat(1024)
            ),
        ),
    ];
    for (name, text) in &cases {
        let t = Instant::now();
        let got = decode_with(exe(), Kind::SvgUnguarded, text.as_bytes(), 48, DEADLINE);
        // A crash is final; running out of time may pass, and is retried.
        if name.starts_with("stack") {
            assert_eq!(got, Decoded::Failed, "{name}");
        } else {
            assert!(got.pixels().is_none(), "{name}");
        }
        assert!(
            t.elapsed() < DEADLINE + Duration::from_millis(500),
            "{name}: {:?}",
            t.elapsed()
        );
    }
    // A helper that does not answer in time is killed.
    let t = Instant::now();
    assert_eq!(
        decode_with(exe(), Kind::Svg, SVG.as_bytes(), 48, Duration::ZERO),
        Decoded::Transient,
        "a missed deadline may pass"
    );
    assert!(t.elapsed() < Duration::from_millis(500));
}

/// The helper gets fds 0 to 2 and nothing else, whatever the Core has open
/// without CLOEXEC, and runs confined.
#[test]
fn the_helper_inherits_nothing_and_is_confined() {
    // A pipe without CLOEXEC, as a careless open in the Core would leave. If
    // the helper held a copy of the write end, the read end would see no end
    // of file once this process closes its own.
    let mut pipe = [0; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    let [read_end, write_end] = pipe;
    let mut child = spawn_helper(exe()).unwrap();
    let pid = child.id();
    unsafe {
        libc::close(write_end);
        libc::fcntl(read_end, libc::F_SETFL, libc::O_NONBLOCK);
    }
    // Other tests here spawn helpers too, and each holds a copy for the
    // moment between its fork and exec. A copy in this helper would last as
    // long as it lives, and it waits on stdin until this test writes.
    let mut pfd = libc::pollfd {
        fd: read_end,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut pfd, 1, PATIENCE.as_millis() as i32) };
    let mut byte = 0u8;
    // SAFETY: a one-byte read from a pipe this test owns.
    let n = unsafe { libc::read(read_end, (&mut byte as *mut u8).cast(), 1) };
    assert_eq!(n, 0, "end of file, not EAGAIN: the helper holds no copy");
    unsafe { libc::close(read_end) };
    // The helper makes itself non-dumpable first thing, which turns its fd
    // table unreadable to this process.
    let deadline = Instant::now() + PATIENCE;
    while std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok() {
        assert!(Instant::now() < deadline, "the helper stayed dumpable");
        std::thread::sleep(Duration::from_millis(5));
    }
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
    assert!(String::from_utf8_lossy(&cmdline).contains(HELPER_ARG));
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    assert!(
        status
            .lines()
            .any(|l| l.starts_with("NoNewPrivs:") && l.ends_with('1')),
        "no new privileges"
    );
    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
    let limit = |name: &str| {
        let line = limits.lines().find(|l| l.starts_with(name)).unwrap();
        line[name.len()..]
            .split_whitespace()
            .take(2)
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(limit("Max address space"), ["268435456", "268435456"]);
    assert_eq!(limit("Max cpu time"), ["2", "3"]);
    assert_eq!(limit("Max core file size"), ["0", "0"]);
    assert_eq!(limit("Max open files"), ["16", "16"]);
    // The helper raised its own OOM score before it turned non-dumpable. The
    // file stays readable (mode 0644) for a non-dumpable process.
    let oom_path = format!("/proc/{pid}/oom_score_adj");
    let deadline = Instant::now() + PATIENCE;
    loop {
        let score = std::fs::read_to_string(&oom_path).unwrap();
        if score.trim() == "1000" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "oom_score_adj stayed {}",
            score.trim()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // Ends at once on a malformed request, with the failure byte.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"nonsense!!!")
        .unwrap();
    let mut reply = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut reply)
        .unwrap();
    assert_eq!(reply, [workspace_core::iconhelper::FAILED]);
    assert!(!child.wait().unwrap().success());
}

/// A helper that cannot start is worth another try later; an executable that
/// is no helper (the Core under a wrapper such as valgrind) is not.
#[test]
fn spawn_failures_are_transient_and_broken_executables_are_not() {
    let missing = Path::new("/nonexistent/workspace-core");
    assert_eq!(
        decode_with(missing, Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
        Decoded::Transient
    );
    for not_a_helper in ["/usr/bin/true", "/usr/bin/false"] {
        if Path::new(not_a_helper).exists() {
            assert_eq!(
                decode_with(
                    Path::new(not_a_helper),
                    Kind::Svg,
                    SVG.as_bytes(),
                    16,
                    DEADLINE
                ),
                Decoded::Failed,
                "{not_a_helper}"
            );
        }
    }
}

/// The kernel's OOM killer ends a helper with SIGKILL before the deadline.
/// That says nothing about the file, so the answer is worth another try. A
/// stand-in executable kills itself the same way, after it leaves a marker
/// that shows it ran: a spawn failure would be Transient too.
#[test]
fn a_helper_killed_by_sigkill_is_transient() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sigkill-helper-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("killed-helper");
    let marker = dir.join("started");
    // The helper runs with an empty environment, so the marker path is in the
    // script; `:` and `kill` are shell builtins and need no PATH.
    std::fs::write(
        &script,
        format!("#!/bin/sh\n: > '{}'\nkill -KILL $$\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A deadline far beyond the kill: an answer well before it came from the
    // SIGKILL, not from the Core giving up.
    let deadline = Duration::from_secs(60);
    let mut took = Duration::ZERO;
    let got = retry_while_busy(
        || {
            let t = Instant::now();
            let got = decode_with(&script, Kind::Svg, SVG.as_bytes(), 16, deadline);
            took = t.elapsed();
            got
        },
        |_| marker.exists(),
    );
    let started = marker.exists();
    let _ = std::fs::remove_file(&marker);
    std::fs::remove_file(&script).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert!(started, "the stand-in never ran");
    assert_eq!(got, Decoded::Transient);
    assert!(
        took < deadline / 2,
        "it ended by itself, not at the deadline: {took:?}"
    );
}

/// A package upgrade unlinks the running Core. The Core runs its helper
/// through `/proc/self/exe`, a link to the mapped file rather than a path, so
/// exec still finds the deleted binary. `/proc/self/fd/N` resolves the same
/// way, and this test can point it at a deleted copy of the Core.
#[test]
fn a_deleted_helper_binary_still_runs() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("deleted-helper-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("workspace-core");
    // The copy's write fd is CLOEXEC and closed when copy returns, before this
    // test forks; only a child another test forked meanwhile may still hold
    // it, until that child execs. retry_while_busy waits that out.
    std::fs::copy(exe(), &copy).unwrap();
    let file = std::fs::File::open(&copy).unwrap();
    std::fs::remove_file(&copy).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    let link = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&file));
    let target = std::fs::read_link(&link).unwrap();
    assert!(
        target.to_string_lossy().ends_with(" (deleted)"),
        "{target:?}"
    );
    let here = workspace_core::icons::render_svg_here(SVG.as_bytes(), 16).unwrap();
    let got = retry_while_busy(
        || decode_with(Path::new(&link), Kind::Svg, SVG.as_bytes(), 16, DEADLINE),
        |got| *got != Decoded::Transient,
    );
    assert_eq!(got, Decoded::Pixels(here));
}

/// Time per icon, helper spawn included, and the helpers' peak memory. Run
/// with `cargo test --release --test icon_helper -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_helper_cost() {
    let svg = std::fs::read("/usr/share/icons/hicolor/scalable/apps/org.gnome.Calculator.svg")
        .unwrap_or_else(|_| SVG.as_bytes().to_vec());
    let png = std::fs::read("/usr/share/icons/AdwaitaLegacy/48x48/legacy/system-file-manager.png")
        .unwrap_or_else(|_| png(48));
    let measure = |label: &str| {
        for (name, kind, data) in [("svg", Kind::Svg, &svg), ("png", Kind::Png, &png)] {
            let runs = 40;
            let t = Instant::now();
            for _ in 0..runs {
                assert!(matches!(
                    decode_with(exe(), kind, data, 96, DEADLINE),
                    Decoded::Pixels(_)
                ));
            }
            let helper = t.elapsed() / runs;
            let t = Instant::now();
            for _ in 0..runs {
                let px = match kind {
                    Kind::Png => workspace_core::icons::render_png_here(data, 96),
                    _ => workspace_core::icons::render_svg_here(data, 96),
                };
                assert!(px.is_some());
            }
            let here = t.elapsed() / runs;
            eprintln!(
                "{label}: {name} ({} bytes) at 96 px: helper {helper:?} per icon, in process {here:?}",
                data.len()
            );
        }
    };
    measure("small parent");
    // The fd-by-fd fallbacks, as on a kernel without CLOSE_RANGE_CLOEXEC or
    // a system without /proc. This forces them for the whole process, which
    // leaves other tests correct, only slower.
    for walk in [FdWalk::Proc, FdWalk::Limit] {
        force_fd_walk(walk);
        let runs = 10;
        let t = Instant::now();
        for _ in 0..runs {
            assert!(matches!(
                decode_with(exe(), Kind::Svg, &svg, 96, DEADLINE),
                Decoded::Pixels(_)
            ));
        }
        eprintln!(
            "small parent: svg with the {walk:?} fd walk: helper {:?} per icon",
            t.elapsed() / runs
        );
    }
    force_fd_walk(FdWalk::Range);
    // fork copies the parent's page tables: measure again with about the
    // Core's resident memory (150 MB) touched in this process.
    let ballast = vec![1u8; 200 << 20];
    measure("200 MB parent");
    assert!(ballast.iter().step_by(4096).all(|&b| b == 1));
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    eprintln!("peak helper RSS: {} KiB", usage.ru_maxrss);
}
