use serde::Deserialize;
use std::{
    io::{Read, Write},
    os::{fd::FromRawFd, unix::net::UnixStream},
    process::ExitCode,
    sync::Arc,
};
use voice_protocol::{ErrorCode, Format, Schema, Speech, Tool, VoiceConfig};
use workspace_voice::{
    audio::PipeWire,
    packs::Pack,
    speech::{Moonshine, Parakeet},
};

// Exercise the real transport without opening a microphone or a Core socket.
// Only a verdict crosses back to Settings, never a tool or model-written text.
async fn try_model(input: &[u8]) -> Result<bool, ErrorCode> {
    let doc = serde_json::from_slice(input).map_err(|_| ErrorCode::InvalidConfig)?;
    let update = VoiceConfig::read(Some(&doc), None);
    if !update.valid {
        return Err(ErrorCode::InvalidConfig);
    }
    let mut config = update.config;
    config.enabled = true;
    let chat = workspace_voice::provider::Chat {
        config: &config,
        schema: Schema::Phase1,
        workspace_count: 4,
        earlier: &[],
        facts: &[],
    };
    if config.format == Format::Text {
        Ok(matches!(
            chat.submit("What is a worktree?").await?,
            Tool::Reply { .. }
        ))
    } else {
        Ok(matches!(
            chat.submit("Which workspace am I on?").await?,
            Tool::WorkspaceInfo {}
        ))
    }
}

fn probe() -> std::io::Result<()> {
    let mut input = Vec::new();
    std::io::stdin().take(4097).read_to_end(&mut input)?;
    let result = if input.len() > 4096 {
        Err(ErrorCode::InvalidConfig)
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(try_model(&input))
    };
    let status = match result {
        Ok(true) => serde_json::json!({"ok":true}),
        Ok(false) => serde_json::json!({"error":"actions"}),
        Err(error) => serde_json::json!({"error":error}),
    };
    writeln!(std::io::stdout(), "{status}")
}

fn settings(args: &[String]) -> bool {
    let (id, status) = match args {
        [cmd, id, rest @ ..]
            if matches!(
                (cmd.as_str(), rest),
                ("--pack-download" | "--pack-verify", []) | ("--pack-import", [_])
            ) =>
        {
            let profile = Speech::deserialize(serde_json::Value::String(id.clone()));
            match profile {
                Ok(profile) => {
                    let result = match cmd.as_str() {
                        "--pack-import" => Pack::import(profile, std::path::Path::new(&rest[0])),
                        "--pack-download" => {
                            Pack::installed(profile).and_then(|pack| pack.download())
                        }
                        _ => Pack::installed(profile).and_then(|pack| pack.verify()),
                    };
                    (
                        Some(profile),
                        if result.is_ok() {
                            "ready"
                        } else {
                            "unavailable"
                        },
                    )
                }
                Err(_) => (None, "unknownPack"),
            }
        }
        _ => (None, "invalidArguments"),
    };
    let ok = status == "ready";
    let _ = writeln!(
        std::io::stdout(),
        "{}",
        serde_json::json!({"id":id,"status":status,"ok":ok})
    );
    ok
}

/// Settings shows and deletes what Voice remembers with this. The words go to
/// its pipe only. A command line can be read by other users, so it has numbers.
fn memory(args: &[String]) -> bool {
    use voice_protocol::memory::Store;
    let run = || -> std::io::Result<serde_json::Value> {
        let store = Store::home().ok_or(std::io::ErrorKind::NotFound)?;
        Ok(match args {
            [list] if list == "list" => {
                let memory = store.load()?;
                serde_json::json!({
                    "ok": true,
                    "facts": memory.facts,
                    "requests": memory.requests,
                    "damaged": store.has_damaged_copy(),
                })
            }
            [remove, id] if remove == "remove" => {
                let id = id.parse().map_err(|_| std::io::ErrorKind::InvalidInput)?;
                // It may be gone already, and then the user has what they want.
                store.change(|m| m.remove(id))?;
                serde_json::json!({"ok": true})
            }
            [clear] if clear == "clear" => {
                store.clear()?;
                serde_json::json!({"ok": true})
            }
            _ => return Err(std::io::ErrorKind::InvalidInput.into()),
        })
    };
    let result = run().unwrap_or_else(|e| {
        let newer = e.kind() == std::io::ErrorKind::Unsupported;
        serde_json::json!({"ok": false, "error": if newer { "newer" } else { "failed" }})
    });
    writeln!(std::io::stdout(), "{result}").is_ok() && result["ok"] == true
}

fn helper() -> std::io::Result<()> {
    use rustix::process::{set_dumpable_behavior, DumpableBehavior};
    use std::os::unix::fs::FileTypeExt;
    set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    if !std::fs::metadata("/proc/self/fd/3")?
        .file_type()
        .is_socket()
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: the Core passes sole ownership of its connected socket on
    // descriptor 3. Check it before creating the runtime or any threads.
    let socket = unsafe { UnixStream::from_raw_fd(3) };
    rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC)?;
    socket.peer_addr()?;
    socket.set_nonblocking(true)?;
    let live = if std::fs::metadata("/proc/self/fd/4").is_ok_and(|m| m.file_type().is_socket()) {
        // SAFETY: Core passes its optional, connected live socket on 4.
        // Take ownership before Tokio can allocate any file descriptors.
        let fd = unsafe { UnixStream::from_raw_fd(4) };
        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
        fd.peer_addr()?;
        fd.set_nonblocking(true)?;
        Some(fd)
    } else {
        None
    };
    // The calling thread owns the microphone deadline. Only live sessions
    // need a second thread to read pixels and prepare model requests.
    let mut builder = if live.is_some() {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(1).thread_name("voice-live");
        builder
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    let rt = builder.enable_all().build()?;
    let result = rt.block_on(async {
        let socket = tokio::net::UnixStream::from_std(socket)?;
        let live = live.map(tokio::net::UnixStream::from_std).transpose()?;
        workspace_voice::serve_with_live(
            socket,
            live,
            Arc::new(PipeWire),
            Arc::new(|id| {
                let pack = Pack::installed(id).map_err(|_| ErrorCode::SpeechPackUnavailable)?;
                match id {
                    Speech::Parakeet => Ok(Box::new(Parakeet::load(pack)?)),
                    _ => Ok(Box::new(Moonshine::load(&pack)?)),
                }
            }),
        )
        .await;
        Ok(())
    });
    rt.shutdown_background();
    result
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let ok = if args.is_empty() {
        helper().is_ok()
    } else if args == ["--live-chatgpt"] {
        workspace_voice::live::account_worker().is_some()
    } else if args[0] == "--chatgpt" {
        workspace_chatgpt::command(&args[1..], workspace_voice::chatgpt::run)
    } else if args[0] == "--claude" {
        workspace_voice::claude::command(&args[1..])
    } else if args == ["--best-live-model"] {
        // The model for answers, then the one for screen tasks.
        let answers = workspace_voice::live::best_answer().map_or("", |a| a.name);
        println!(
            "{answers}\n{}",
            workspace_voice::live::best_local().unwrap_or_default()
        );
        true
    } else if args == ["--try-model"] {
        probe().is_ok()
    } else if args[0] == "--memory" {
        memory(&args[1..])
    } else if args == ["--watch-microphones"] {
        PipeWire::watch().is_ok()
    } else {
        settings(&args)
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_unknown_profiles_before_any_download() {
        assert!(!settings(&[
            "--pack-download".into(),
            "../untrusted".into()
        ]));
        assert!(!settings(&["--pack-verify".into()]));
        assert!(!settings(&[
            "--pack-import".into(),
            "moonshine-small".into()
        ]));
    }
}
