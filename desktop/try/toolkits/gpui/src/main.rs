//! Throwaway: the test program with GPUI. The text field only takes plain keys: GPUI has no text
//! field of its own, and one with input methods is several hundred lines (see its `input` example).

#[allow(dead_code)]
#[path = "../../shell/src/spec.rs"]
mod spec;

use gpui::{
    AnyWindowHandle, App, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, Size,
    UniformListScrollHandle, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, div, img, layer_shell::*, point, popup::*, prelude::*, px, rgb, rgba,
    uniform_list,
};
use spec::*;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

type Popup = Rc<Cell<Option<AnyWindowHandle>>>;

struct Bar {
    grow: Grow,
    hover: Option<usize>,
    popup: Popup,
    first: bool,
    clock: bool,
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.first) {
            window.on_next_frame(|_, _| log_start());
        }
        if bench("anim") {
            eprintln!("drawn=1");
        }
        let width = f32::from(window.viewport_size().width);
        if self.grow.step(self.hover) {
            window.request_animation_frame();
        }
        let icons = (0..12).map(|i| {
            div()
                .id(("icon", i))
                .absolute()
                .left(px(icon_x(i, width)))
                .top(px(4.0))
                .size(px(CELL))
                .flex()
                .items_center()
                .justify_center()
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    if *over {
                        this.hover = Some(i);
                    } else if this.hover == Some(i) {
                        this.hover = None;
                    }
                    cx.notify();
                }))
                .child(img(PathBuf::from(icon_path(ICONS[i]))).size(px(self.grow.size(i))))
        });
        let mut bar = div()
            .relative()
            .size_full()
            .bg(rgba(0x18181cbf))
            .rounded(px(RADIUS))
            .text_color(rgb(0xeeeeee))
            .text_size(px(14.0))
            .children(icons);
        if self.clock {
            let (x, w) = clock(width);
            bar = bar.child(
                div()
                    .absolute()
                    .left(px(x))
                    .w(px(w))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(clock_text())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| this.open(x, window, cx)),
                    ),
            );
        }
        bar
    }
}

impl Bar {
    fn open(&mut self, x: f32, window: &mut Window, cx: &mut Context<Self>) {
        let parent = window.window_handle();
        if let Some(old) = self.popup.take() {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        let clicked = Instant::now();
        let options = PopupOptions {
            parent,
            anchor_rect: Bounds::new(point(px(x + 64.0), px(0.)), Size::new(px(1.), px(40.))),
            anchor: PopupAnchor::Bottom,
            gravity: PopupGravity::BottomLeft,
            constraint_adjustment: PopupConstraintAdjustment::empty(),
            offset: point(px(0.), px(0.)),
            grab: true,
        };
        let window_options = WindowOptions {
            titlebar: None,
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                Size::new(px(POPUP.0 as f32), px(POPUP.1 as f32)),
            ))),
            window_background: WindowBackgroundAppearance::Transparent,
            kind: WindowKind::AnchoredPopup(options),
            // The default caps a window without focus at 30 frames a second.
            inactive_frame_interval: None,
            ..Default::default()
        };
        let opened = cx.open_window(window_options, move |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Menu { focus, typed: String::new(), scroll: Default::default(), offset: 0.0, clicked: Some(clicked) }
            })
        });
        let popup = self.popup.clone();
        cx.spawn(async move |_, _| match opened.await {
            Ok(handle) => popup.set(Some(handle.into())),
            Err(e) => eprintln!("popup: {e}"),
        })
        .detach();
    }
}

struct Menu {
    focus: FocusHandle,
    typed: String,
    scroll: UniformListScrollHandle,
    offset: f32,
    clicked: Option<Instant>,
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(clicked) = self.clicked.take() {
            window.on_next_frame(move |_, _| {
                eprintln!("popup_ms={:.1}", clicked.elapsed().as_secs_f64() * 1000.0);
            });
        }
        if bench("scroll") {
            eprintln!("drawn=1");
            self.offset = (self.offset + 4.0) % (ROWS as f32 * ROW_H - 436.0);
            self.scroll.0.borrow().base_handle.set_offset(point(px(0.), px(-self.offset)));
            window.request_animation_frame();
        }
        let shown = if self.typed.is_empty() { "Search".into() } else { self.typed.clone() };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "backspace" => {
                        this.typed.pop();
                    }
                    _ => {
                        if let Some(c) = &e.keystroke.key_char {
                            this.typed.push_str(c);
                        }
                    }
                }
                cx.notify();
            }))
            .size_full()
            .flex()
            .flex_col()
            .p(px(8.))
            .gap(px(8.))
            .bg(rgba(0x18181cbf))
            .rounded(px(RADIUS))
            .text_color(rgb(0xeeeeee))
            .text_size(px(14.0))
            .child(div().h(px(28.)).px(px(8.)).flex().items_center().bg(rgb(0x3c3c44)).child(shown))
            .child(
                uniform_list("rows", ROWS, |range, _, _| {
                    range
                        .map(|i| div().h(px(ROW_H)).px(px(4.)).child(row(i)))
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.scroll)
                .flex_grow(1.0),
            )
    }
}

fn surface(cx: &mut App, edge: Anchor, clock: bool, popup: Popup) {
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            Size::new(px(0.), px(BAR_H as f32)),
        ))),
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "try".into(),
            anchor: edge | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(px(BAR_H as f32)),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
            ..Default::default()
        }),
        ..Default::default()
    };
    let first = clock;
    let opened = cx.open_window(options, move |_, cx| {
        cx.new(|cx| {
            if clock {
                cx.spawn(async move |this, cx| {
                    loop {
                        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
                        cx.background_executor().timer(Duration::from_secs(60 - now % 60)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
            Bar { grow: Grow::default(), hover: None, popup, first, clock }
        })
    });
    cx.spawn(async move |_| {
        if let Err(e) = opened.await {
            eprintln!("layer surface: {e:#}");
        }
    })
    .detach();
}

fn main() {
    eprintln!("pid={}", std::process::id());
    gpui_platform::application().run(|cx: &mut App| {
        let popup = Popup::default();
        surface(cx, Anchor::TOP, true, popup.clone());
        if std::env::var_os("DOCK").is_some() {
            surface(cx, Anchor::BOTTOM, false, popup);
        }
    });
}
