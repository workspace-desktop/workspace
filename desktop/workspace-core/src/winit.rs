//! Nested winit backend: opens a window inside the host session, drives input,
//! and renders the [`Space`](smithay::desktop::Space) (and the output's layer
//! surfaces) each frame.
//!
//! `smithay::desktop::space::render_output` renders the output's layer-shell
//! surfaces automatically (background/bottom below windows, top/overlay above).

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

use crate::{CalloopData, WorkspaceCore};

smithay::backend::renderer::element::render_elements! {
    /// The winit frame: the shell chrome over the 1:1 scene.
    pub(crate) WinitSceneElements<=GlesRenderer>;
    Unlock=crate::session_lock::UnlockElement,
    Cover=crate::stylefade::CoverElement,
    Chrome=crate::overlay::OverlayElement,
    /// The edge-snap preview and the snap assist (`crate::snap`).
    Snap=crate::snap::SnapElement,
    Scene=crate::scene::SceneElement,
    /// What the user drags.
    Drag=crate::cursor::CursorElements<GlesRenderer>,
    /// The overview or the workspace slide, which replace the 1:1 scene.
    Overview=crate::overview::OverviewElement,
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
    state.memory.nested();
    state.memory_prepare();
    state.arm_layout_config_watch();
    state.start_fake_gamepad();
    // Nested runs on the host GPU (no auto-detection here), but the env
    // override must still reach clients via Core1.ReducedAnimations.
    state
        .shared
        .set_reduced_animations(state.reduced_animations);

    // Nested window size: `WORKSPACE_WINIT_SIZE=WxH` (logical px) overrides the
    // 1280x800 default, so the shell can be exercised at real monitor resolutions
    // (1440p, 4K) without a TTY. Malformed values fall back to the default.
    let size = std::env::var("WORKSPACE_WINIT_SIZE")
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
            .with_title("workspace-core")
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
    // so GPU-buffer clients (browsers, GTK4-GL, OBS, mpv) use hardware buffers
    // instead of falling back to wl_shm or software GL. Use the EGL render node for
    // default feedback when available, falling back to a plain format list otherwise.
    {
        use smithay::backend::renderer::ImportDma;
        let mut b = backend.borrow_mut();
        let renderer = b.renderer();
        let render_node =
            smithay::backend::egl::EGLDevice::device_for_display(renderer.egl_context().display())
                .ok()
                .and_then(|dev| dev.try_get_render_node().ok().flatten());
        state.init_dmabuf_global(render_node.map(|n| n.dev_id()), renderer.dmabuf_formats());
        if let Some(node) = render_node {
            state.winit_capture_dmabuf = crate::imagecopy::dmabuf_constraints_from(
                node.dev_id(),
                renderer.egl_context().dmabuf_render_formats(),
            );
        }
        drop(b);
        state.winit_backend = Some(Rc::clone(&backend));
    }

    // Install the type-erased "ask the window to redraw" callback that
    // `WorkspaceCore::queue_redraw` drives through the Timer.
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
            make: "Workspace".into(),
            model: "workspace-core (winit)".into(),
        },
    );
    let _global = output.create_global::<WorkspaceCore>(display_handle);
    // Nested scale test lever: WORKSPACE_WINIT_SCALE=1.5 runs the whole session
    // at a fractional scale without a TTY — the only way to eyeball HiDPI
    // rendering (chrome placement, client crispness) on the host.
    let winit_scale = std::env::var("WORKSPACE_WINIT_SCALE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| (0.5..=3.0).contains(s))
        .unwrap_or(1.0);
    // Flipped180 here is the nested backend's scanout arrangement (the window's
    // rows are GL-oriented already), not a rotation: captures must not fold it in
    // (`WorkspaceCore::visible_transform`).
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
        move |state: &mut WorkspaceCore, region, path: &std::path::Path, want: Option<&str>| {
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
        move |state: &mut WorkspaceCore,
              region,
              scene: crate::screenshot::CaptureScene,
              target: &mut Option<crate::screenshot::CaptureTarget>,
              sink: &mut dyn crate::screenshot::CaptureSink| {
            let mut b = cap_backend.borrow_mut();
            crate::screenshot::capture_offscreen(
                state,
                b.renderer(),
                &cap_output,
                region,
                scene,
                Some(target),
                sink,
            )
        },
    ));

    let copy_backend = Rc::clone(&backend);
    data.state.nested_copy = Some(Rc::new(move |surface| {
        if let Ok(mut backend) = copy_backend.try_borrow_mut() {
            crate::pictures::copy(backend.renderer(), surface);
        }
    }));

    let live_backend = Rc::clone(&backend);
    data.state.live.nested = Some(Rc::new(move |state| {
        if let Ok(mut backend) = live_backend.try_borrow_mut() {
            state.live_render(backend.renderer());
            true
        } else {
            false
        }
    }));
    let mut damage_tracker = OutputDamageTracker::from_output(&output);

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
                    state.reveal.layers_changed = true;
                    // Reflow the active tiling layout (tiles, gutters AND tab strips
                    // are all derived from the work area, which just changed).
                    state.arrange_all();
                    // The output geometry changed: repaint at the next frame.
                    state.refresh_outputs_snapshot();
                    state.queue_redraw();
                }
                WinitEvent::Input(event) => state.process_input_event(event),
                WinitEvent::Focus(false) => state.voice_session(false),
                WinitEvent::Focus(true) => {
                    state.voice_session(true);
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
                    state.last_redraw_at = Some(frame_started);
                    state.advance_voice_ink();

                    // The scene chrome (drop pill, tab strips + labels, constraint
                    // tints) is gathered by crate::overlay::chrome_elements INSIDE the
                    // bind below — it needs the bound renderer for texture imports.
                    let mut backend = backend.borrow_mut();
                    // EGL rejects buffer age queries before the first live
                    // frame and after a screenshot bound an offscreen texture.
                    let age = if backend.egl_surface().is_current() {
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
                    let mut voice_indicator = false;
                    let render_result = match backend.bind() {
                        Err(e) => {
                            tracing::error!(?e, "winit: bind failed; skipping frame");
                            state.queue_redraw(); // retry on the next tick
                            None
                        }
                        Ok((renderer, mut framebuffer)) => {
                            let protected = state.locked() || state.idle.blanked();
                            if !protected {
                                state.ws_slide_tick();
                                state.keep_dialogs_in_front(None);
                                crate::barhide::track_pointer(state);
                                state.slide_bars(&output);
                                crate::backdrop::snapshot_tick(state, renderer, &output);
                            }
                            let mut elements = if protected {
                                state.lock_elements(renderer, &output)
                                    .into_iter()
                                    .map(WinitSceneElements::Overview)
                                    .collect()
                            } else if let Some(warning) = state.memory_elements(renderer, &output) {
                                warning.into_iter().map(WinitSceneElements::Chrome).collect()
                            } else if let Some(watch) = crate::agent_watch::full_elements(state, renderer, &output) {
                                watch.into_iter().map(WinitSceneElements::Chrome).collect()
                            } else {
                                let recomposed = state.scene_recomposed(&output);
                                let at = state.seat.get_pointer().map(|p| p.current_location());
                                let geo = state.space.output_geometry(&output).unwrap_or_default();
                                let scale = output.current_scale().fractional_scale();
                                let mut elements: Vec<WinitSceneElements> =
                                    crate::cursor::drag_icon_elements(renderer, state, at.unwrap_or_default(), geo, scale)
                                        .into_iter()
                                        .map(WinitSceneElements::Drag)
                                        .collect();
                                // The system modal goes in front of everything else.
                                elements.extend(
                                    crate::overview::modal_elements(state, renderer, &output)
                                        .into_iter()
                                        .map(|e| WinitSceneElements::Scene(crate::scene::SceneElement::Surface(e))),
                                );
                                if let Some(dim) = state.memory_dim(&output) {
                                    elements.push(crate::overview::OverviewElement::Chrome(dim).into());
                                }
                                let voice_at = elements.len();
                                if recomposed {
                                    // No 1:1 pass here: let go of its close pictures
                                    // (see `Polish::release_pictures`).
                                    state.polish.release_pictures(&output.name());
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
                                        crate::overview::overview_elements(state, renderer, &output, false)
                                    } else {
                                        // Workspace-switch slide: the workspaces on screen glide
                                        // over a static wallpaper.
                                        crate::overview::slide_elements(
                                            state, renderer, &output, false,
                                        )
                                    };
                                    elements.extend(scene.into_iter().map(WinitSceneElements::Overview));
                                } else {
                                    // The 1:1 scene with the shell chrome on top, shared with the
                                    // udev render path. See crate::overlay::chrome_elements and
                                    // crate::scene::scene_elements.
                                    let oscale = output.current_scale().fractional_scale();
                                    elements.extend(
                                        crate::snap::snap_elements(state, renderer, &output, oscale)
                                            .into_iter()
                                            .map(WinitSceneElements::Snap),
                                    );
                                    elements.extend(
                                        crate::overlay::chrome_elements(
                                            state,
                                            renderer,
                                            &output,
                                            oscale,
                                            true,
                                        )
                                            .into_iter()
                                            .map(WinitSceneElements::Chrome),
                                    );
                                    elements.extend(
                                        crate::scene::scene_elements(state, renderer, &output, crate::scene::ScenePass::Primary)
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
                                let voice = state.voice_elements(renderer, &output, &elements[voice_at..]);
                                voice_indicator = !voice.is_empty();
                                let (live, recording) = state.live_elements(renderer, &output);
                                state.keep_marks(&output, &live, &voice);
                                elements.splice(voice_at..voice_at, voice.into_iter().map(WinitSceneElements::Chrome));
                                if state.agent_watch.is_some() {
                                    let watch = crate::agent_watch::elements(state, renderer, &output, &elements);
                                    elements.splice(..0, watch.into_iter().map(WinitSceneElements::Chrome));
                                }
                                voice_indicator |= recording;
                                let at = if state.agent_watch.is_some() { 0 } else { voice_at };
                                elements.splice(at..at, live.into_iter().map(WinitSceneElements::Chrome));
                                state.paint_unlock(&output, &mut elements);
                                state.paint_style_fade(renderer, &output, &mut elements, 0, voice_indicator);
                                elements
                            };
                            let size = state.space.output_geometry(&output).unwrap_or_default().size;
                            if let Some(shade) = state.idle.shade(&output, size) {
                                elements.insert(0, WinitSceneElements::Overview(crate::overview::OverviewElement::Chrome(shade)));
                            }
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
                        // A nested window never changes a monitor's mode: the
                        // intro starts on its first frame (crate::intro).
                        state.intro_note_frame(&output, false);
                        if let Err(e) = backend.submit(Some(damage)) {
                            // Swap failed (lost EGL surface / driver error): drop the
                            // frame, retry next tick, and DON'T send frame callbacks for
                            // a frame the client never saw.
                            tracing::error!(?e, "winit: buffer submit failed; skipping frame");
                            state.queue_redraw();
                            submit_failed = true;
                        }
                    }
                    if !rendered || submit_failed { state.interrupt_voice(); }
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
                        state.memory.submitted(&output);
                        state.memory.presented(&output, &state.loop_handle);
                        if had_damage {
                            state.voice.submitted(&output, voice_indicator, frame_started);
                            // Wakes copy_with_damage requests held for this output.
                            // Never inline: the capture borrows this backend.
                            state.screencopy_output_damaged(&output);
                            let elapsed = frame_started.elapsed();
                            state.perf.record_frame(elapsed);
                            if cfg!(debug_assertions) && state.memory_shows() {
                                tracing::info!(micros = elapsed.as_micros(), "nested memory frame");
                            }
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
                        state.lock.nested_frame();
                    }
                    if rendered && !submit_failed && !state.locked() && !state.idle.blanked() {
                        let now = state.start_time.elapsed();
                        let throttle = Some(Duration::from_millis(16));
                        // Covered tabs are hidden only in the normal scene; the overview and
                        // the slide show them as thumbnails that must keep animating.
                        let covered_hidden = !state.scene_recomposed(&output);
                        state.space.elements().for_each(|window| {
                            if covered_hidden && crate::layout::is_covered(window) {
                                return; // under a stack's active tab: nothing to draw for
                            }
                            window.send_frame(&output, now, throttle, |_, _| Some(output.clone()))
                        });
                        // Flip and Flow draw some windows the loop above skips.
                        state.send_switcher_card_frames(&output, now);
                        crate::barhide::send_frames(state, &output, now, throttle);
                        // Xwayland waits for this callback before it will update
                        // the cursor image in a pointer-inclusive capture.
                        for surface in state.pointer_surfaces() {
                            smithay::desktop::utils::send_frames_surface_tree(
                                &surface, &output, now, throttle, |_, _| Some(output.clone()),
                            );
                        }
                    }
                    drop(backend);

                    state.space.refresh();
                    state.popups.cleanup();
                    let _ = display.flush_clients();
                    state.last_redraw_at = Some(std::time::Instant::now());

                    if state.locked() || state.idle.blanked() { return; }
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
                        || state.overview_spread_gliding()
                        || state.ws_slide_anim_active()
                        || state.session_anim_active()
                        || state.hotplug_pulse_active()
                        || state.polish.anim_active(std::time::Instant::now())
                        || state.switcher_anim_active()
                        || state.layout_anim_active()
                        || state.snap_anim_active()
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
            }
        })?;

    // Kick the first frame so the initial output (and any early clients) paints.
    data.state.queue_redraw();

    Ok(())
}
