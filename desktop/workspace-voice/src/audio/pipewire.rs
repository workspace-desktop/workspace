use super::{now_ns, AudioSource, Input, PERIOD_NS};
use pipewire::{
    self as pw,
    loop_::Timeout,
    properties::properties,
    spa,
    stream::{StreamFlags, StreamState},
    types::ObjectType,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};
use voice_protocol::{
    ErrorCode::{self, DeviceLost, MicrophoneUnavailable as Unavailable},
    Microphone,
};

pub struct PipeWire;

type Nodes = HashMap<u32, (Microphone, String)>;

#[derive(Default)]
struct Devices {
    nodes: Rc<RefCell<Nodes>>,
    default: Rc<RefCell<Option<String>>>,
}

impl Devices {
    fn resolve(&self, saved: Option<&Microphone>) -> Result<(u32, Microphone, String), ErrorCode> {
        let nodes = self.nodes.borrow();
        let default = self.default.borrow();
        let name = saved
            .map(|m| &m.name)
            .or(default.as_ref())
            .ok_or(Unavailable)?;
        let mut exact = nodes.iter().filter(|(_, (mic, _))| &mic.name == name);
        let Some((&id, (mic, serial))) = exact.next() else {
            // A label can suggest a rename, but another device can share it.
            if let Some(saved) = saved {
                let matches = nodes
                    .values()
                    .filter(|(mic, _)| mic.description == saved.description);
                if matches.count() == 1 {
                    return Err(ErrorCode::MicrophoneRenamed);
                }
            }
            return Err(Unavailable);
        };
        if exact.next().is_some() {
            return Err(Unavailable);
        }
        Ok((id, mic.clone(), serial.clone()))
    }

    // Capture refuses a name that two inputs share, so never offer one.
    fn choices(&self) -> Vec<Microphone> {
        let nodes = self.nodes.borrow();
        let mut names = HashMap::new();
        for (mic, _) in nodes.values() {
            *names.entry(&mic.name).or_insert(0) += 1;
        }
        let single = nodes.values().filter(|(mic, _)| names[&mic.name] == 1);
        single.map(|(mic, _)| mic.clone()).take(128).collect()
    }

    fn listen(&self, registry: &pw::registry::RegistryRc) -> pw::registry::Listener {
        let reg = registry.clone();
        let sources = self.nodes.clone();
        let removed = self.nodes.clone();
        let selected = self.default.clone();
        let metadata = Rc::new(RefCell::new(None));
        let current = metadata.clone();
        let cleared = selected.clone();
        registry
            .add_listener_local()
            .global(move |global| {
                let Some(props) = global.props.as_ref() else {
                    return;
                };
                if global.type_ == ObjectType::Node {
                    let (Some(class), Some(name), Some(serial)) = (
                        props.get("media.class"),
                        props.get("node.name"),
                        props.get("object.serial"),
                    ) else {
                        return;
                    };
                    if microphone(class, name)
                        && props.get("device.class") != Some("monitor")
                        && serial.parse::<u64>().is_ok()
                    {
                        if name.len() > 256 {
                            return;
                        }
                        let mic = Microphone {
                            name: name.into(),
                            description: device_label(name, props.get("node.description")),
                        };
                        if mic.is_valid() {
                            sources
                                .borrow_mut()
                                .insert(global.id, (mic, serial.to_owned()));
                        }
                    }
                } else if global.type_ == ObjectType::Metadata
                    && props.get("metadata.name") == Some("default")
                {
                    let Ok(proxy) = reg.bind::<pw::metadata::Metadata, _>(global) else {
                        return;
                    };
                    let selected = selected.clone();
                    let listener = proxy
                        .add_listener_local()
                        .property(move |subject, key, _, value| {
                            if subject == 0
                                && (key.is_none() || key == Some("default.audio.source"))
                            {
                                *selected.borrow_mut() = value
                                    .filter(|v| v.len() <= 4096)
                                    .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
                                    .and_then(|v| {
                                        v.get("name")?
                                            .as_str()
                                            .filter(|name| {
                                                voice_protocol::valid_device_text(name, 256)
                                            })
                                            .map(str::to_owned)
                                    });
                            }
                            0
                        })
                        .register();
                    metadata.replace(Some((global.id, listener, proxy)));
                }
            })
            .global_remove(move |id| {
                removed.borrow_mut().remove(&id);
                if current
                    .borrow()
                    .as_ref()
                    .is_some_and(|(key, ..)| *key == id)
                {
                    current.take();
                    cleared.take();
                }
            })
            .register()
    }
}

impl PipeWire {
    /// Settings uses the same registry as capture. Never create a stream here.
    pub fn watch() -> Result<(), ErrorCode> {
        use std::io::Write;
        pw::init();
        let main = pw::main_loop::MainLoopRc::new(None).map_err(|_| Unavailable)?;
        let context = pw::context::ContextRc::new(&main, None).map_err(|_| Unavailable)?;
        let core = context.connect_rc(None).map_err(|_| Unavailable)?;
        let registry = core.get_registry_rc().map_err(|_| Unavailable)?;
        let devices = Devices::default();
        let _registry = devices.listen(&registry);
        let pending = Rc::new(Cell::new(core.sync(0).map_err(|_| Unavailable)?));
        let waiting = pending.clone();
        let ready = Rc::new(Cell::new(false));
        let synced = ready.clone();
        let failed = Rc::new(Cell::new(false));
        let failure = failed.clone();
        let _core = core
            .add_listener_local()
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == waiting.get() {
                    synced.set(true);
                }
            })
            .error(move |_, _, _, _| failure.set(true))
            .register();
        // Also exit if Settings crashes while the registry is idle.
        let disconnected = failed.clone();
        use spa::support::system::IoFlags;
        let _pipe =
            main.loop_()
                .add_io(std::io::stdout(), IoFlags::ERR | IoFlags::HUP, move |_| {
                    disconnected.set(true)
                });
        let mut previous = String::new();
        let mut asked = false;
        let mut listed = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let wait = match listed {
                true => Timeout::Infinite,
                false => Timeout::Finite(deadline.saturating_duration_since(Instant::now())),
            };
            if main.loop_().iterate(wait) < 0 || failed.get() {
                break;
            }
            let late = !listed && Instant::now() >= deadline;
            if !ready.get() && !late {
                continue;
            }
            if !asked {
                if late {
                    break; // PipeWire does not answer, so there is no list.
                }
                // The first round only announces the metadata. Its values, with
                // the system input among them, arrive in the next one.
                asked = true;
                ready.set(false);
                pending.set(core.sync(0).map_err(|_| Unavailable)?);
                continue;
            }
            // A stalled session manager only leaves the system input unknown.
            ready.set(true);
            listed = true;
            let snapshot = serde_json::json!({
                "sources": devices.choices(),
                "default": *devices.default.borrow()
            })
            .to_string();
            if snapshot != previous {
                writeln!(std::io::stdout(), "{snapshot}").map_err(|_| Unavailable)?;
                previous = snapshot;
            }
        }
        Err(Unavailable)
    }
}

fn device_label(name: &str, description: Option<&str>) -> String {
    if let Some(label) = description.filter(|s| voice_protocol::valid_device_text(s, 128)) {
        return label.to_owned();
    }
    let mut label = name.trim().to_owned();
    while label.len() > 128 {
        label.pop();
    }
    label
}

fn microphone(class: &str, name: &str) -> bool {
    class == "Audio/Source"
        && !name.is_empty()
        && !name.ends_with(".monitor")
        && !name.starts_with("monitor.")
}

fn process(stream: &pw::stream::Stream, input: &mut Input) -> Result<(), ErrorCode> {
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return Ok(());
    };
    if input.stopped() {
        return Ok(());
    }
    let header = buffer.find_meta::<spa::buffer::meta::MetaHeader>();
    use spa::buffer::meta::MetaHeaderFlags;
    if let Some(header) = header {
        let flags = header.flags();
        if flags.contains(MetaHeaderFlags::CORRUPTED)
            || (input.needs_every_sample() && flags.contains(MetaHeaderFlags::DISCONT))
        {
            return Err(DeviceLost);
        }
    }
    let pts = header.map(|h| h.pts()).filter(|v| *v > 0);
    let data = buffer.datas_mut().first_mut().ok_or(DeviceLost)?;
    if data
        .chunk()
        .flags()
        .contains(spa::buffer::ChunkFlags::CORRUPTED)
    {
        return Err(DeviceLost);
    }
    let start = data.chunk().offset() as usize;
    let size = data.chunk().size() as usize;
    let end = start.checked_add(size).ok_or(DeviceLost)?;
    let bytes = data
        .data()
        .and_then(|b| b.get(start..end))
        .ok_or(DeviceLost)?;
    let now = now_ns();
    let duration = (size as u64 / 2) * PERIOD_NS;
    let first = match pts {
        Some(pts) => (pts as u64).min(now.saturating_sub(duration)),
        None => {
            let time = stream.time().map_err(|_| DeviceLost)?;
            let rate = time.rate();
            let delay =
                (time.delay().unsigned_abs() as u128 * u128::from(rate.num) * 1_000_000_000)
                    .checked_div(u128::from(rate.denom))
                    .ok_or(DeviceLost)?;
            let at = u64::try_from(time.now()).map_err(|_| DeviceLost)?.min(now);
            at.saturating_sub(duration)
                .saturating_sub(delay.try_into().map_err(|_| DeviceLost)?)
        }
    };
    input.push(first, bytes)
}

impl AudioSource for PipeWire {
    fn record(&self, input: Input) -> Result<(), ErrorCode> {
        pw::init();
        let main = pw::main_loop::MainLoopRc::new(None).map_err(|_| Unavailable)?;
        let (wake_tx, wake_rx) = std::os::unix::net::UnixStream::pair().map_err(|_| Unavailable)?;
        let _ = wake_tx.set_nonblocking(true);
        let _ = wake_rx.set_nonblocking(true);
        let _wake = main
            .loop_()
            .add_io(wake_rx, spa::support::system::IoFlags::IN, |fd| {
                use std::io::Read;
                let mut buf = [0u8; 16];
                let _ = fd.read(&mut buf);
            });
        let gate_wake = input.gate.clone();
        struct ClearWake(std::sync::Arc<super::Gate>);
        impl Drop for ClearWake {
            fn drop(&mut self) {
                self.0.set_pw_wake(None);
            }
        }
        gate_wake.set_pw_wake(Some(wake_tx));
        let _clear_wake = ClearWake(gate_wake);
        let context = pw::context::ContextRc::new(&main, None).map_err(|_| Unavailable)?;
        let core = context.connect_rc(None).map_err(|_| Unavailable)?;
        let registry = core.get_registry_rc().map_err(|_| Unavailable)?;
        let devices = Devices::default();
        let _registry = devices.listen(&registry);
        // Wait for the complete registry before checking the saved name.
        let pending = core.sync(0).map_err(|_| Unavailable)?;
        let ready = Rc::new(Cell::new(false));
        let synced = ready.clone();
        let error = Rc::new(Cell::new(None));
        let failure = error.clone();
        let _core = core
            .add_listener_local()
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    synced.set(true);
                }
            })
            .error(move |_, _, _, _| failure.set(Some(DeviceLost)))
            .register();
        let tick = || {
            if main
                .loop_()
                .iterate(Timeout::Finite(Duration::from_millis(25)))
                < 0
            {
                return Err(DeviceLost);
            }
            error.get().map_or(Ok(()), Err)
        };
        // A saved choice never falls back to the system source.
        let (id, serial) = loop {
            if input.stopped() {
                return Ok(());
            }
            tick()?;
            if !ready.get() {
                continue;
            }
            match devices.resolve(input.microphone.as_ref()) {
                Ok((id, mic, serial)) => {
                    let _ = input.gate.device.set(mic.description);
                    break (id, serial);
                }
                Err(Unavailable) if input.microphone.is_none() => continue,
                Err(error) => return Err(error),
            }
        };
        let props = properties! {
            "media.type" => "Audio",
            "media.category" => "Capture",
            "media.role" => "Communication",
            "stream.capture.sink" => "false",
            "target.object" => serial.as_str(),
            "node.dont-fallback" => "true",
            "node.dont-move" => "true",
        };
        let gate = input.gate.clone();
        let stream =
            pw::stream::StreamBox::new(&core, "Workspace Voice", props).map_err(|_| Unavailable)?;
        let lost = error.clone();
        let failed = error.clone();
        let _listener = stream
            .add_local_listener_with_user_data(input)
            .state_changed(move |_, _, old, new| {
                if matches!(new, StreamState::Error(_) | StreamState::Unconnected)
                    || matches!(old, StreamState::Streaming) && matches!(new, StreamState::Paused)
                {
                    lost.set(Some(DeviceLost))
                }
            })
            .process(move |stream, input| {
                if let Err(e) = process(stream, input) {
                    failed.set(Some(e))
                }
            })
            .register()
            .map_err(|_| Unavailable)?;
        let mut format = spa::param::audio::AudioInfoRaw::new();
        format.set_format(spa::param::audio::AudioFormat::S16LE);
        format.set_rate(16000);
        format.set_channels(1);
        let object = spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: format.into(),
        };
        let bytes = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(object),
        )
        .map_err(|_| Unavailable)?
        .0
        .into_inner();
        let format = spa::pod::Pod::from_bytes(&bytes).ok_or(Unavailable)?;
        let flags =
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT;
        if gate.stopped() {
            return Ok(());
        }
        stream
            .connect(spa::utils::Direction::Input, None, flags, &mut [format])
            .map_err(|_| Unavailable)?;
        while !gate.stopped() {
            tick()?;
            if devices
                .nodes
                .borrow()
                .get(&id)
                .is_none_or(|(_, current)| current != &serial)
            {
                return Err(DeviceLost);
            }
        }
        stream.disconnect().map_err(|_| DeviceLost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_use_output_or_monitor() {
        assert!(!microphone("Audio/Sink", "alsa_output"));
        assert!(!microphone("Audio/Source", "alsa_output.monitor"));
        assert!(microphone("Audio/Source", "alsa_input"));
    }

    #[test]
    fn unusable_description_falls_back_to_the_node_name() {
        let name = "alsa_input.test";
        assert_eq!(device_label(name, Some(&"x".repeat(129))), name);
        assert_eq!(device_label(name, Some("bad\nlabel")), name);
        assert_eq!(device_label(&"音".repeat(50), None), "音".repeat(42));
    }

    #[test]
    fn shared_names_are_not_offered() {
        let devices = Devices::default();
        let add = |id, name: String| {
            let description = "Microphone".into();
            let mic = Microphone { name, description };
            devices.nodes.borrow_mut().insert(id, (mic, id.to_string()));
        };
        for id in 0..260 {
            add(id, format!("pair-{}", id / 2));
        }
        assert!(devices.choices().is_empty());
        add(260, "single".into());
        assert_eq!(devices.choices()[0].name, "single");
    }

    #[test]
    fn saved_name_never_falls_back_to_description_or_default() {
        let devices = Devices::default();
        devices.default.replace(Some("other".into()));
        let mic = |name: &str, description: &str| Microphone {
            name: name.into(),
            description: description.into(),
        };
        let saved = mic("old", "USB mixer");
        devices
            .nodes
            .borrow_mut()
            .insert(1, (mic("other", "HDMI"), "11".into()));
        assert_eq!(devices.resolve(Some(&saved)), Err(Unavailable));
        assert_eq!(devices.resolve(None).unwrap().0, 1);
        devices
            .nodes
            .borrow_mut()
            .insert(2, (mic("new", "USB mixer"), "12".into()));
        assert_eq!(
            devices.resolve(Some(&saved)),
            Err(ErrorCode::MicrophoneRenamed)
        );
        devices
            .nodes
            .borrow_mut()
            .insert(3, (mic("new-2", "USB mixer"), "13".into()));
        assert_eq!(devices.resolve(Some(&saved)), Err(Unavailable));
        devices
            .nodes
            .borrow_mut()
            .insert(4, (mic("old", "Updated label"), "14".into()));
        assert_eq!(devices.resolve(Some(&saved)).unwrap().0, 4);
    }
}
