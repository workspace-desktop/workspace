//! Throwaway: the test program with iced and iced_layershell.

#[allow(dead_code)]
#[path = "../../shell/src/spec.rs"]
mod spec;

use iced::widget::{Space, column, container, mouse_area, operation, row, scrollable, stack, svg, text, text_input};
use iced::{Color, Element, Length, Subscription, Task, border, keyboard, window};
use iced_layershell::actions::IcedNewPopupSettings;
use iced_layershell::build_pattern::daemon;
use iced_layershell::reexport::{
    Anchor, KeyboardInteractivity, NewLayerShellSettings, PopupAnchor, PopupGravity,
};
use iced_layershell::settings::{LayerShellSettings, Settings};
use iced_layershell::to_layer_message;
use spec::*;
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    grow: Grow,
    hover: Option<usize>,
    moving: bool,
    bar: Option<window::Id>,
    dock: Option<window::Id>,
    popup: Option<window::Id>,
    typed: String,
    offset: f32,
    clock: String,
    first: bool,
    clicked: Option<Instant>,
}

#[to_layer_message(multi)]
#[derive(Debug, Clone)]
enum Message {
    Frame,
    Minute,
    Opened(window::Id),
    Closed(window::Id),
    Hover(usize),
    Unhover(usize),
    Open,
    Typed(String),
    Escape,
}

fn panel(_: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Color::from_rgba8(24, 24, 28, 0.75).into()),
        border: border::rounded(RADIUS),
        text_color: Some(Color::from_rgb8(238, 238, 238)),
        ..Default::default()
    }
}

fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::Opened(id) => {
            if state.bar.is_none() {
                state.bar = Some(id);
                if std::env::var_os("DOCK").is_some() {
                    let id = window::Id::unique();
                    state.dock = Some(id);
                    return Task::done(Message::NewLayerShell {
                        settings: NewLayerShellSettings {
                            size: Some((0, BAR_H)),
                            exclusive_zone: Some(BAR_H as i32),
                            anchor: Anchor::Bottom | Anchor::Left | Anchor::Right,
                            ..Default::default()
                        },
                        id,
                    });
                }
            } else if state.popup == Some(id) {
                if let Some(clicked) = state.clicked.take() {
                    eprintln!("popup_ms={:.1}", clicked.elapsed().as_secs_f64() * 1000.0);
                }
                return operation::focus("search");
            }
        }
        Message::Frame => {
            if std::mem::take(&mut state.first) {
                log_start();
            }
            state.moving = state.grow.step(state.hover);
            if bench("scroll") && state.popup.is_some() {
                state.offset = (state.offset + 4.0) % (ROWS as f32 * ROW_H - 436.0);
                let to = operation::AbsoluteOffset { x: 0.0, y: state.offset };
                return operation::scroll_to("rows", to);
            }
        }
        Message::Minute => state.clock = clock_text(),
        Message::Hover(i) => (state.hover, state.moving) = (Some(i), true),
        Message::Unhover(i) if state.hover == Some(i) => (state.hover, state.moving) = (None, true),
        Message::Open => {
            // A second popup on the bar while one is open is a protocol error that ends iced.
            if state.popup.is_some() {
                return update(state, Message::Escape);
            }
            let Some(bar) = state.bar else { return Task::none() };
            let id = window::Id::unique();
            state.popup = Some(id);
            state.clicked = Some(Instant::now());
            let settings = IcedNewPopupSettings::new(bar, POPUP, (1280 - 8, 0, 1, BAR_H as i32))
                .anchor(PopupAnchor::Bottom)
                .gravity(PopupGravity::BottomLeft);
            return Task::done(Message::NewPopUp { settings, id });
        }
        Message::Typed(t) => state.typed = t,
        Message::Escape => {
            if let Some(id) = state.popup.take() {
                return iced_runtime::task::effect(iced_runtime::Action::Window(
                    iced_runtime::window::Action::Close(id),
                ));
            }
        }
        Message::Closed(id) if state.popup == Some(id) => {
            state.popup = None;
            state.typed.clear();
        }
        _ => {}
    }
    Task::none()
}

fn view(state: &State, id: window::Id) -> Element<'_, Message> {
    if (bench("anim") && state.bar == Some(id)) || (bench("scroll") && state.popup == Some(id)) {
        eprintln!("drawn=1");
    }
    if state.popup == Some(id) {
        let rows = column((0..ROWS).map(|i| {
            container(text(row_text(i)).size(14).shaping(text::Shaping::Advanced))
                .height(ROW_H)
                .width(Length::Fill)
                .into()
        }));
        let content = column![
            text_input("Search", &state.typed).id("search").on_input(Message::Typed).size(14),
            scrollable(rows).id("rows").height(Length::Fill),
        ]
        .spacing(8)
        .padding(8);
        return container(content).width(Length::Fill).height(Length::Fill).style(panel).into();
    }
    let icons = row((0..12).map(|i| {
        let size = state.grow.size(i);
        mouse_area(
            container(svg(svg::Handle::from_path(icon_path(ICONS[i]))).width(size).height(size))
                .center_x(CELL)
                .center_y(CELL),
        )
        .on_enter(Message::Hover(i))
        .on_exit(Message::Unhover(i))
        .into()
    }))
    .spacing(GAP);
    let mut layers = stack![container(icons).center_x(Length::Fill).center_y(Length::Fill)];
    if state.bar == Some(id) {
        let clock = mouse_area(container(text(&state.clock).size(14)).center_x(64).center_y(Length::Fill))
            .on_press(Message::Open);
        layers = layers.push(row![Space::new().width(Length::Fill), clock, Space::new().width(8)]);
    }
    container(layers).width(Length::Fill).height(Length::Fill).style(panel).into()
}

fn row_text(i: usize) -> String {
    spec::row(i)
}

fn subscription(state: &State) -> Subscription<Message> {
    let mut all = vec![
        window::open_events().map(Message::Opened),
        window::close_events().map(Message::Closed),
        // Not `keyboard::listen`: the focused text field takes Escape for itself.
        iced::event::listen_with(|e, _, _| match e {
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(keyboard::key::Named::Escape),
                ..
            }) => Some(Message::Escape),
            _ => None,
        }),
        Subscription::run(minutes),
    ];
    // Frames are only asked for while something moves: every one of them redraws the surface.
    if state.first || state.moving || bench("anim") || (bench("scroll") && state.popup.is_some()) {
        all.push(window::frames().map(|_| Message::Frame));
    }
    Subscription::batch(all)
}

fn minutes() -> impl iced::futures::Stream<Item = Message> {
    let (mut send, receive) = iced::futures::channel::mpsc::channel(1);
    std::thread::spawn(move || {
        loop {
            let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
            std::thread::sleep(Duration::from_secs(60 - now % 60));
            if send.try_send(Message::Minute).is_err() {
                return;
            }
        }
    });
    receive
}

fn main() -> Result<(), iced_layershell::Error> {
    eprintln!("pid={}", std::process::id());
    daemon(
        || State { clock: clock_text(), first: true, ..Default::default() },
        || "try".to_string(),
        update,
        view,
    )
    .subscription(subscription)
    .style(|_, _| iced::theme::Style {
        background_color: Color::TRANSPARENT,
        text_color: Color::WHITE,
    })
    .settings(Settings {
        layer_settings: LayerShellSettings {
            size: Some((0, BAR_H)),
            exclusive_zone: BAR_H as i32,
            anchor: Anchor::Top | Anchor::Left | Anchor::Right,
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
}
