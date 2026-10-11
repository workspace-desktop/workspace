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
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Transform, SERIAL_COUNTER},
};

use crate::{CalloopData, TheCore};

smithay::backend::renderer::element::render_elements! {
    /// The winit frame: the shell chrome over the 1:1 scene.
    WinitSceneElements<=GlesRenderer>;
    Chrome=crate::overlay::OverlayElement<GlesRenderer>,
    Scene=crate::scene::SceneElement,
    /// The overview or the workspace slide, which replace the 1:1 scene.
    Overview=crate::overview::OverviewElement<GlesRenderer>,
}

pub fn init_winit(
    event_loop: &mut EventLoop<'static, CalloopData>,
    data: &mut CalloopData,
) -> Result<(), Box<dyn std::error::Error>> {
    let display_handle = &mut data.display_handle;
    let state = &mut data.state;
    state.perf.backend = "winit";
    state.shared.set_stats_json(state.perf.stats_json());
    state.arm_hud_timer();
    state.arm_layout_config_watch();
    // Nested runs on the host GPU (no auto-detection here), but the env
    // override must still reach clients via Core1.ReducedAnimations.
    state
        .shared
        .set_reduced_animations(state.reduced_animations);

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
            .with_inner_size(smithay::reexports::winit::dpi::LogicalSize::new(
                size.0, size.1,
            ))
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
    // Nested scale test lever: THESHELL_WINIT_SCALE=1.5 runs the whole session
    // at a fractional scale without a TTY — the only way to eyeball HiDPI
    // rendering (chrome placement, client crispness) on the host.
    let winit_scale = std::env::var("THESHELL_WINIT_SCALE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| (0.5..=3.0).contains(s))
        .unwrap_or(1.0);
    // Flipped180 here is the nested backend's scanout arrangement (the window's
    // rows are GL-oriented already), not a rotation: captures must not fold it in
    // (`TheCore::visible_transform`).
    state.nested_output_flip = true;
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(smithay::output::Scale::Fractional(winit_scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    state.space.map_output(&output, (0, 0));
    state.update_preferred_scales();
    // Register with the display-config layer so Outputs1.GetState reports the
    // nested output (read-only there: Apply refuses on this backend).
    state.displays.connected.insert(
        "winit".to_string(),
        crate::edid::MonitorIdentity::from_connector("winit"),
    );
    state.refresh_outputs_snapshot();

    // Install the offscreen screenshot hook (Core1.Screenshot): renders the current
    // scene into a fresh texture on demand — never coupled to presented frames, which
    // an occluded nested window stops receiving. Borrow safety: the hook is invoked
    // from the bus-command dispatch (its own event source), never inside the winit
    // Redraw handler, so the backend RefCell is free to borrow.
    let shot_backend = Rc::clone(&backend);
    let shot_output = output.clone();
    data.state.screenshot_hook = Some(Rc::new(
        move |state: &mut TheCore, region, path: &std::path::Path, want: Option<&str>| {
            // Nested: one window, one output. A request for any other screen has no
            // answer here, and silently capturing the only one would hand back a
            // picture of something the caller did not ask for.
            if want.is_some_and(|w| w != shot_output.name()) {
                tracing::warn!(output = ?want, "capture: the nested backend has one output");
                return;
            }
            let mut b = shot_backend.borrow_mut();
            crate::screenshot::capture_to_png(state, b.renderer(), &shot_output, region, path);
        },
    ));
    // The raw-pixel sibling for zwlr_screencopy: renders the scene and returns the RGBA
    // read-back for the compositor to blit into a client's shm buffer.
    let cap_backend = Rc::clone(&backend);
    let cap_output = output.clone();
    data.state.capture_hook = Some(Rc::new(
        move |state: &mut TheCore,
              region,
              cursor,
              target: &mut Option<crate::screenshot::CaptureTarget>,
              sink: &mut dyn crate::screenshot::CaptureSink| {
            let mut b = cap_backend.borrow_mut();
            crate::screenshot::capture_offscreen(
                state,
                b.renderer(),
                &cap_output,
                region,
                crate::screenshot::CaptureScene { cursor, upright: false },
                Some(target),
                sink,
            )
        },
    ));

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
                    state.arrange_all();
                    // The output geometry changed: repaint at the next frame.
                    state.refresh_outputs_snapshot();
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
                    let frame_started = std::time::Instant::now();

                    // The scene chrome (drop pill, tab strips + labels, constraint
                    // tints) is gathered by crate::overlay::chrome_elements INSIDE the
                    // bind below — it needs the bound renderer for texture imports.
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
                    let mut blur_work = None;
                    let render_result = match backend.bind() {
                        Err(e) => {
                            tracing::error!(?e, "winit: bind failed; skipping frame");
                            state.queue_redraw(); // retry on the next tick
                            None
                        }
                        Ok((renderer, mut framebuffer)) => {
                        bound_once = true;
                        let recomposed = state.overview_render_active() || { if state.ws_slide.is_some() && !state.ws_slide_anim_active() { state.ws_slide = None; /* ws_slide settled */ } state.ws_slide_active_for(&output) };
                        // The system modal goes in front of everything.
                        let mut elements: Vec<WinitSceneElements> =
                            crate::overview::modal_elements(state, renderer, &output)
                                .into_iter()
                                .map(|e| WinitSceneElements::Scene(crate::scene::SceneElement::Surface(e)))
                                .collect();
                        if recomposed {
                            // Overview mode: the scene is recomposed (backdrop, the
                            // shrunken rounded tile, the workspace strip, the bar on
                            // top) instead of space::render_output's 1:1 composition.
                            // The normal overlays (drop pill, tab chrome) belong to
                            // the 1:1 scene and are skipped with it.
                            // The exit fade must cover the overview too (logout
                            // from the power menu while it's open).
                            if let Some(alpha) = state.shutdown_fade_alpha() {
                                let geo =
                                    state.space.output_geometry(&output).unwrap_or_default();
                                // Alpha in the buffer color: full damage per fade
                                // frame (see overlay.rs for the dirty-rect story).
                                state
                                    .shutdown_fade_buffer
                                    .update(geo.size, [0.0, 0.0, 0.0, alpha]);
                                elements.push(WinitSceneElements::Overview(
                                    crate::overview::OverviewElement::Chrome(
                                        smithay::backend::renderer::element::solid::SolidColorRenderElement::from_buffer(
                                            &state.shutdown_fade_buffer,
                                            (0, 0),
                                            output.current_scale().fractional_scale(),
                                            1.0,
                                            smithay::backend::renderer::element::Kind::Unspecified,
                                        ),
                                    ),
                                ));
                            }
                            let scene = if state.overview_render_active() {
                                let t = state.overview_t();
                                crate::overview::overview_elements::<GlesRenderer>(
                                    state, renderer, &output, t, false,
                                )
                            } else {
                                // Workspace-switch slide: both workspaces glide over
                                // a static wallpaper (clears state.ws_slide when done).
                                crate::overview::slide_elements::<GlesRenderer>(
                                    state, renderer, &output,
                                )
                            };
                            elements.extend(scene.into_iter().map(WinitSceneElements::Overview));
                        } else {
                            // The 1:1 scene with the shell chrome on top, shared with the
                            // udev render path. See crate::overlay::chrome_elements and
                            // crate::scene::scene_elements.
                            let oscale = output.current_scale().fractional_scale();
                            elements.extend(
                                crate::overlay::chrome_elements(state, renderer, oscale)
                                    .into_iter()
                                    .map(WinitSceneElements::Chrome),
                            );
                            elements.extend(
                                crate::scene::scene_elements(state, renderer, &output, true)
                                    .into_iter()
                                    .map(WinitSceneElements::Scene),
                            );
                        }
                        blur_work = crate::blur::apply(
                            state,
                            renderer,
                            &output,
                            &output,
                            &mut elements,
                            crate::blur::Pass::Live,
                            |b| WinitSceneElements::Scene(crate::scene::SceneElement::Blur(b)),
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
                                tracing::error!(?e, "winit: frame render failed; skipping frame");
                                state.queue_redraw();
                                None
                            }
                        }
                        }
                    };

                    // `damage == None` means the OutputDamageTracker found nothing
                    // to repaint (RenderOutputResult::skipped): don't swap buffers
                    // and don't send frame callbacks — a client that did not commit
                    // gets no callback, which is exactly the desired idle behaviour.
                    // `render_result == None` means bind/render failed: skip the swap,
                    // but STILL run the cleanup below.
                    let rendered = render_result.is_some();
                    // For the blur's frame-time guard: compose time here, and
                    // after the swap the whole time less one refresh interval,
                    // since a swap with vsync blocks until the host takes the
                    // buffer (see crate::blur::flip_cost).
                    let composed = frame_started.elapsed();
                    let had_damage = render_result.as_ref().is_some_and(|r| r.damage.is_some());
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
                    // Diagnostics: painted-and-presented frames time the full
                    // compose+submit; a clean no-damage pass counts as a skip.
                    if rendered && !submit_failed {
                        if had_damage {
                            // Wakes copy_with_damage requests held for this output.
                            // Never inline: the capture borrows this backend.
                            state.screencopy_output_damaged(&output);
                            state.perf.record_frame(frame_started.elapsed());
                            let refresh = output.current_mode().map_or(60_000, |m| m.refresh);
                            let cost = crate::blur::flip_cost(frame_started.elapsed(), composed, refresh);
                            crate::blur::note_frame(state, &output, cost, blur_work);
                        } else {
                            state.perf.record_skip();
                            // Blur work still ran for this frame: it counts, by
                            // its sync point when the chain ran.
                            if crate::blur::skipped_frame(state, &output, frame_started, blur_work) {
                                state.queue_redraw();
                            }
                        }
                        if let Some(json) = state.perf.stats_json_if_stale() {
                            state.shared.set_stats_json(json);
                        }
                    }
                    if rendered && !submit_failed {
                        let now = state.start_time.elapsed();
                        let throttle = Some(Duration::from_millis(16));
                        // Covered tabs are hidden only in the normal scene; the overview and
                        // the slide show them as thumbnails that must keep animating.
                        let covered_hidden = !(state.overview_render_active() || state.ws_slide_active_for(&output));
                        state.space.elements().for_each(|window| {
                            if covered_hidden && crate::layout::is_covered(window) {
                                return; // under a stack's active tab: nothing to draw for
                            }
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
                    let overlay_anim_active = state.drag_preview_since.is_some_and(|since| {
                        state.start_time.elapsed().saturating_sub(since)
                            < Duration::from_millis(120)
                    });
                    if (overlay_anim_active && state.drag_preview.is_some())
                        || state.overview_anim_active()
                        || state.ws_slide_anim_active()
                        || state.session_anim_active()
                        || state.hotplug_pulse_active()
                        || state.polish.anim_active(std::time::Instant::now())
                        || state.layout_anim_active()
                    {
                        // A layout glide (Smeary) moves windows each frame: re-arrange first.
                        if state.layout_anim_active() {
                            state.arrange_all();
                        }
                        state.queue_redraw();
                    }
                }
                WinitEvent::CloseRequested => {
                    // Set the shutdown flag the manual dispatch loop polls, not
                    // just the loop-signal ping (which the loop no longer treats
                    // as an exit) — else closing the nested window spins instead
                    // of exiting.
                    state.finish_shutdown();
                }
                _ => (),
            }
        })?;

    // Kick the first frame so the initial output (and any early clients) paints.
    data.state.queue_redraw();

    Ok(())
}
