//! Nested winit backend: opens a window inside the host session, drives input,
//! and renders the [`Space`](smithay::desktop::Space) (and the output's layer
//! surfaces) each frame.
//!
//! `smithay::desktop::space::render_output` renders the output's layer-shell
//! surfaces automatically (background/bottom below windows, top/overlay above),
//! so the bar will appear here once layer-shell is wired in M0.2 — no change to
//! this file is needed for that.

use std::{cell::RefCell, rc::Rc, time::Duration};

use smithay::{
    backend::{
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    desktop::space::render_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Transform, SERIAL_COUNTER},
};

use crate::{CalloopData, TheCore};

pub fn init_winit(
    event_loop: &mut EventLoop<'static, CalloopData>,
    data: &mut CalloopData,
) -> Result<(), Box<dyn std::error::Error>> {
    let display_handle = &mut data.display_handle;
    let state = &mut data.state;

    // Nested window size: `THESHELL_WINIT_SIZE=WxH` (logical px) overrides the
    // 1280x800 default, so the shell can be exercised at real monitor resolutions
    // (1440p, 4K) without a TTY. Malformed values fall back to the default.
    let size = std::env::var("THESHELL_WINIT_SIZE")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once(['x', 'X'])?;
            Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?))
        })
        .filter(|(w, h)| (*w >= 320.0 && *w <= 16384.0) && (*h >= 240.0 && *h <= 16384.0))
        .unwrap_or((1280.0, 800.0));
    let (backend, winit) = winit::init_from_attributes::<GlesRenderer>(
        smithay::reexports::winit::window::Window::default_attributes()
            .with_inner_size(smithay::reexports::winit::dpi::LogicalSize::new(size.0, size.1))
            .with_title("the-core")
            .with_visible(true),
    )?;
    // The backend owns the nested window. It is shared (single calloop thread, so
    // `Rc<RefCell>` is sound and the borrows never overlap) between the winit
    // event source — which borrows it mutably to render each frame — and the
    // `winit_redraw` callback below, which borrows it briefly to ask the window
    // for a redraw. The public smithay API only exposes `&WinitWindow` (no owned
    // `Arc`), and winit's `Window` is not `Clone`, so sharing the whole backend is
    // the way to reach `request_redraw()` from the detached redraw Timer.
    let backend = Rc::new(RefCell::new(backend));

    // Advertise zwp_linux_dmabuf_v1 with the formats the nested renderer can import,
    // so GPU-buffer clients (browsers, GTK4-GL, mpv) don't fall back to wl_shm.
    // Nested there is no DRM node → a plain format list (no default feedback). Keep the
    // backend reachable from state so dmabuf imports can be validated against THIS
    // renderer (see DmabufHandler::dmabuf_imported).
    {
        use smithay::backend::renderer::ImportDma;
        state.init_dmabuf_global(None, backend.borrow_mut().renderer().dmabuf_formats());
        state.winit_backend = Some(Rc::clone(&backend));
    }

    // Install the type-erased "ask the window to redraw" callback that
    // `TheCore::queue_redraw` drives through the Timer.
    let redraw_backend = Rc::clone(&backend);
    state.winit_redraw = Some(Rc::new(move || {
        redraw_backend.borrow().window().request_redraw();
    }));

    let mode = Mode {
        size: backend.borrow().window_size(),
        refresh: 60_000,
    };

    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "the-shell".into(),
            model: "the-core (winit)".into(),
        },
    );
    let _global = output.create_global::<TheCore>(display_handle);
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    state.space.map_output(&output, (0, 0));

    // Install the offscreen screenshot hook (Core1.Screenshot): renders the current
    // scene into a fresh texture on demand — never coupled to presented frames, which
    // an occluded nested window stops receiving. Borrow safety: the hook is invoked
    // from the bus-command dispatch (its own event source), never inside the winit
    // Redraw handler, so the backend RefCell is free to borrow.
    let shot_backend = Rc::clone(&backend);
    let shot_output = output.clone();
    data.state.winit_screenshot = Some(Rc::new(
        move |state: &mut TheCore, region, path: &std::path::Path| {
            let mut b = shot_backend.borrow_mut();
            crate::screenshot::capture_to_png(state, b.renderer(), &shot_output, region, path);
        },
    ));
    // The raw-pixel sibling for zwlr_screencopy: renders the scene and returns the RGBA
    // read-back for the compositor to blit into a client's shm buffer.
    let cap_backend = Rc::clone(&backend);
    let cap_output = output.clone();
    data.state.winit_capture = Some(Rc::new(move |state: &mut TheCore, region| {
        let mut b = cap_backend.borrow_mut();
        crate::screenshot::capture_offscreen(state, b.renderer(), &cap_output, region)
    }));

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    // Becomes true after the first `bind()`. Until then the EGL surface has never
    // been made current, so querying its buffer age returns BAD_SURFACE (logged at
    // ERROR by smithay even though we swallow the value) — so skip the query on the
    // first frame and pass age 0 (full repaint), which is correct anyway.
    let mut bound_once = false;

    event_loop
        .handle()
        .insert_source(winit, move |event, _, data| {
            let display = &mut data.display_handle;
            let state = &mut data.state;

            match event {
                WinitEvent::Resized { size, .. } => {
                    output.change_current_state(
                        Some(Mode {
                            size,
                            refresh: 60_000,
                        }),
                        None,
                        None,
                        None,
                    );
                    // Re-arrange layer surfaces (exclusive zones) for the new size.
                    smithay::desktop::layer_map_for_output(&output).arrange();
                    // Reflow the active tiling layout (tiles, gutters AND tab strips
                    // are all derived from the work area, which just changed).
                    state.with_layout(|layout, space, area| layout.arrange(space, area));
                    // The output geometry changed: repaint at the next frame.
                    state.queue_redraw();
                }
                WinitEvent::Input(event) => state.process_input_event(event),
                WinitEvent::Focus(true) => {
                    // The nested window regained focus (e.g. returning from the host
                    // GNOME overview while running nested). The Core's keyboard focus
                    // never changed, so clients got no wl_keyboard.enter — and a GTK
                    // client like the launcher then has no focus-within, so keys go
                    // nowhere. Re-assert the current focus (leave→enter) to wake it up.
                    if let Some(keyboard) = state.seat.get_keyboard() {
                        let focus = keyboard.current_focus();
                        if focus.is_some() {
                            let serial = SERIAL_COUNTER.next_serial();
                            keyboard.set_focus(state, None, serial);
                            let serial = SERIAL_COUNTER.next_serial();
                            keyboard.set_focus(state, focus, serial);
                        }
                    }
                }
                WinitEvent::Redraw => {
                    // Clear the gate BEFORE rendering so the next damage source
                    // (the calloop loop is single-threaded, so it can only be a
                    // *later* dispatch) re-arms the Timer cleanly for the next frame.
                    state.redraw_queued = false;

                    // Animation progress for overlays (0..1 over ANIM_DURATION since
                    // the preview zone appeared); 1.0 = no animation in flight.
                    const ANIM_DURATION: Duration = Duration::from_millis(120);
                    let progress = state
                        .drag_preview_since
                        .map(|since| {
                            let elapsed = state.start_time.elapsed().saturating_sub(since);
                            (elapsed.as_secs_f32() / ANIM_DURATION.as_secs_f32()).min(1.0)
                        })
                        .unwrap_or(1.0);

                    // Gather scene overlays (drag drop pill, stack tab strips, future
                    // extension actors) BEFORE borrowing the space — building them
                    // mutates the buffers; the returned elements own their data.
                    let mut overlays = crate::overlay::drop_pill_elements::<GlesRenderer>(
                        state.drag_preview,
                        &mut state.drop_pill,
                        1.0,
                        progress,
                    );
                    let tab_bars = state.with_layout(|layout, _, _| layout.tab_bars().to_vec());

                    // Snapshot each window's title + app_id for the tab labels/icons
                    // (built below, once the renderer is bound) — only when there's a
                    // stack to label.
                    let mut titles: std::collections::HashMap<crate::layout::WinId, String> =
                        std::collections::HashMap::new();
                    let mut app_ids: std::collections::HashMap<crate::layout::WinId, String> =
                        std::collections::HashMap::new();
                    if !tab_bars.is_empty() {
                        for w in state.space.elements() {
                            let Some(id) = crate::layout::window_state(w).map(|s| s.id) else {
                                continue;
                            };
                            let Some(surface) = w.toplevel().map(|t| t.wl_surface().clone()) else {
                                continue;
                            };
                            let (title, app_id) = smithay::wayland::compositor::with_states(
                                &surface,
                                |states| {
                                    let d = states
                                        .data_map
                                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>();
                                    match d {
                                        Some(d) => {
                                            let g = d.lock().unwrap();
                                            (g.title.clone(), g.app_id.clone())
                                        }
                                        None => (None, None),
                                    }
                                },
                            );
                            titles.insert(id, title.unwrap_or_default());
                            app_ids.insert(id, app_id.unwrap_or_default());
                        }
                    }

                    // Tiles whose window can't satisfy its min/max size (it overflows
                    // the tile, or can't fill it) — flagged with an amber indicator.
                    let tile_rects = state.with_layout(|layout, _, _| layout.tiles());
                    let constrained: Vec<_> = tile_rects
                        .into_iter()
                        .filter(|&(win, tile)| {
                            let Some(surface) = state
                                .space
                                .elements()
                                .find(|w| {
                                    crate::layout::window_state(w).is_some_and(|s| s.id == win)
                                })
                                .and_then(|w| w.toplevel().map(|t| t.wl_surface().clone()))
                            else {
                                return false;
                            };
                            let (min, max) = smithay::wayland::compositor::with_states(
                                &surface,
                                |states| {
                                    let mut cached = states
                                        .cached_state
                                        .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                                    let c = cached.current();
                                    (c.min_size, c.max_size)
                                },
                            );
                            (min.w > 0 && tile.size.w < min.w)
                                || (min.h > 0 && tile.size.h < min.h)
                                || (max.w > 0 && tile.size.w > max.w)
                                || (max.h > 0 && tile.size.h > max.h)
                        })
                        .collect();

                    let mut backend = backend.borrow_mut();
                    // buffer_age feeds the damage tracker so it can reuse the
                    // previous buffer's contents (only meaningful once bound — see
                    // `bound_once`). On the very first frame pass 0 (full repaint).
                    let age = if bound_once {
                        backend.buffer_age().unwrap_or(0)
                    } else {
                        0
                    };
                    // A transient GL/EGL error here (host VT-switch, suspend/resume,
                    // window resize, GPU reset, or resource exhaustion) must DROP THE
                    // FRAME — None — never unwind the calloop thread and kill the session.
                    // We still fall through to the cleanup below (refresh / popups /
                    // flush_clients) so a dropped frame doesn't stall clients.
                    let render_result = match backend.bind() {
                        Err(e) => {
                            tracing::error!(?e, "winit: bind failed; skipping frame");
                            state.queue_redraw(); // retry on the next tick
                            None
                        }
                        Ok((renderer, mut framebuffer)) => {
                        bound_once = true;
                        let res = if state.overview_render_active() {
                            // Overview mode: the scene is recomposed (backdrop, the
                            // shrunken rounded tile, the workspace strip, the bar on
                            // top) — hand the damage tracker the overview's element
                            // list instead of space::render_output's 1:1 composition.
                            // The normal overlays (drop pill, tab chrome) belong to
                            // the 1:1 scene and are skipped with it.
                            let t = state.overview_t();
                            let elements = crate::overview::overview_elements::<GlesRenderer>(
                                state, renderer, &output, t,
                            );
                            match damage_tracker.render_output(
                                renderer,
                                &mut framebuffer,
                                age,
                                &elements,
                                [0.1, 0.1, 0.1, 1.0],
                            ) {
                                Ok(r) => Some(r),
                                Err(e) => {
                                    tracing::error!(?e, "winit: overview render failed; skipping frame");
                                    state.queue_redraw();
                                    None
                                }
                            }
                        } else {
                        // Overlays render front-to-back (index 0 on top), so push the
                        // tab LABELS before the solid tab BACKGROUNDS — the text must
                        // sit on top of its segment fill. Labels need the renderer to
                        // import their text textures, hence built here inside the bind.
                        overlays.extend(crate::overlay::tab_label_elements(
                            renderer,
                            &tab_bars,
                            &titles,
                            &app_ids,
                            &mut state.text_renderer,
                            &mut state.tab_chrome,
                            1.0,
                        ));
                        // A throttled icon decode must be retried on a LATER frame —
                        // the loop is demand-driven, so without arming a redraw the
                        // tab would keep its stale/absent icon indefinitely.
                        if let Some(at) = state.tab_chrome.icon_retry_at() {
                            let wait = at
                                .saturating_duration_since(std::time::Instant::now())
                                .max(Duration::from_millis(1));
                            let timer = smithay::reexports::calloop::timer::Timer::from_duration(wait);
                            let _ = state.loop_handle.insert_source(timer, |_, _, data| {
                                data.state.queue_redraw();
                                smithay::reexports::calloop::timer::TimeoutAction::Drop
                            });
                        }
                        overlays.extend(crate::overlay::tab_bar_elements::<GlesRenderer>(
                            &tab_bars,
                            &mut state.tab_buffers,
                            1.0,
                        ));
                        // The constraint tint sits closest to the window (added last =
                        // bottom of the overlay stack), so tabs/labels stay on top.
                        overlays.extend(crate::overlay::constraint_elements::<GlesRenderer>(
                            &constrained,
                            &mut state.constraint_buffers,
                            1.0,
                        ));
                        match render_output::<_, crate::overlay::OverlayElement<GlesRenderer>, _, _>(
                            &output,
                            renderer,
                            &mut framebuffer,
                            1.0,
                            age,
                            [&state.space],
                            &overlays,
                            &mut damage_tracker,
                            [0.1, 0.1, 0.1, 1.0],
                        ) {
                            Ok(r) => Some(r),
                            Err(e) => {
                                tracing::error!(?e, "winit: frame render failed; skipping frame");
                                state.queue_redraw();
                                None
                            }
                        }
                        };
                        res
                        }
                    };

                    // `damage == None` means the OutputDamageTracker found nothing
                    // to repaint (RenderOutputResult::skipped): don't swap buffers
                    // and don't send frame callbacks — a client that did not commit
                    // gets no callback, which is exactly the desired idle behaviour.
                    // `render_result == None` means bind/render failed: skip the swap,
                    // but STILL run the cleanup below.
                    let rendered = render_result.is_some();
                    let mut submit_failed = false;
                    if let Some(damage) = render_result.and_then(|r| r.damage) {
                        if let Err(e) = backend.submit(Some(damage)) {
                            // Swap failed (lost EGL surface / driver error): drop the
                            // frame, retry next tick, and DON'T send frame callbacks for
                            // a frame the client never saw.
                            tracing::error!(?e, "winit: buffer submit failed; skipping frame");
                            state.queue_redraw();
                            submit_failed = true;
                        }
                    }
                    // Send frame callbacks whenever a render RAN for committed surfaces — even a
                    // damage-less frame — as long as we didn't fail to present it. A
                    // `wl_surface.frame` callback means "now is a good time to draw", NOT "your
                    // pixels changed": withholding it on a damage-less commit wedges GTK4's frame
                    // clock, so a live bar edit (an anchor change that doesn't repaint) never
                    // re-commits and the bar won't move until an unrelated input event.
                    // No spin: rendering is demand-driven (a render runs only after a client
                    // commit → queue_redraw → a one-shot FRAME_INTERVAL timer), and GTK commits
                    // only when it has new content, so once the bar settles there's no commit →
                    // no render → idle. (The 16ms throttle is inert today — the scanout closure
                    // always matches — and is only future-proofing for a real scanout closure.)
                    if rendered && !submit_failed {
                        let now = state.start_time.elapsed();
                        let throttle = Some(Duration::from_millis(16));
                        state.space.elements().for_each(|window| {
                            window.send_frame(&output, now, throttle, |_, _| Some(output.clone()))
                        });
                        for layer in smithay::desktop::layer_map_for_output(&output).layers() {
                            layer.send_frame(&output, now, throttle, |_, _| Some(output.clone()));
                        }
                    }
                    drop(backend);

                    state.space.refresh();
                    state.popups.cleanup();
                    let _ = display.flush_clients();

                    // NO unconditional request_redraw here (that was the busy loop).
                    // Damage that arrives later (a future dispatch — the loop is
                    // single-threaded, so nothing runs *during* this render) calls
                    // queue_redraw() and arms the next Timer on its own.
                    //
                    // EXCEPTION: an overlay animation in flight needs to keep
                    // painting until it settles. This self-terminates at progress
                    // >= 1.0, so it's a bounded burst, not the old busy loop. The
                    // overview's entry/exit zoom rides the same scheme.
                    if (progress < 1.0 && state.drag_preview.is_some())
                        || state.overview_anim_active()
                    {
                        state.queue_redraw();
                    }
                }
                WinitEvent::CloseRequested => {
                    state.loop_signal.stop();
                }
                _ => (),
            }
        })?;

    // Kick the first frame so the initial output (and any early clients) paints.
    data.state.queue_redraw();

    Ok(())
}
