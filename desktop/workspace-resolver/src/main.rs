//! `workspace-resolver` — Workspace's DNS forwarder.
//!
//! A stub resolver that listens on loopback, forwards to the upstreams you
//! configure, and lets you say *how* they should be used: strictly in order,
//! round-robin, by measured speed, or all at once with the first answer winning.
//! Upstreams may be plain UDP/TCP, DNS-over-TLS or DNS-over-HTTPS.
//!
//! It exists because nothing in the standard Linux stack does all of that:
//! systemd-resolved has DoT but only sticky failover and no DoH at all; dnsmasq
//! can race its upstreams but speaks no encryption; NetworkManager rejects DoH
//! outright. The policy is the feature, and the policy is what lives here — the
//! protocol itself is hickory's.
//!
//! Modes:
//! ```text
//! workspace-resolver                 # run
//! workspace-resolver --check         # validate the config and exit
//! workspace-resolver --probe NAME    # resolve NAME through the configured upstreams,
//!                              # WITHOUT binding — how the settings app proves a
//!                              # config works before pointing the system at it
//! ```
//! `SIGHUP` re-reads the config and swaps the upstreams and policy in place,
//! without dropping the listening sockets.

use workspace_resolver::{config, handler, server, DEFAULT_LOG_FILTER};

use std::process::ExitCode;
use std::time::Instant;

use config::{config_path, Config};

/// Exit codes the settings app and the systemd unit can act on, rather than
/// having to scrape the log.
mod exit {
    /// The config is missing, unparseable, or refused by validation.
    pub const BAD_CONFIG: u8 = 78; // EX_CONFIG
    /// The listeners could not be bound.
    pub const CANNOT_BIND: u8 = 73; // EX_CANTCREAT
    /// A `--probe` lookup failed.
    pub const PROBE_FAILED: u8 = 69; // EX_UNAVAILABLE
}

fn main() -> ExitCode {
    // RUST_LOG, when set and valid, replaces the default filter entirely, so
    // `RUST_LOG=hickory_server=info` brings the per-query lines back for
    // debugging.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER)),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut check_only = false;
    let mut probe: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--check" => check_only = true,
            "--probe" => match iter.next() {
                Some(name) => probe = Some(name.clone()),
                None => {
                    eprintln!("--probe needs a name to look up");
                    return ExitCode::from(exit::BAD_CONFIG);
                }
            },
            "--help" | "-h" => {
                println!(
                    "workspace-resolver — Workspace's DNS forwarder\n\n\
                     workspace-resolver                 run\n\
                     workspace-resolver --check         validate the config and exit\n\
                     workspace-resolver --probe NAME    resolve NAME upstream without binding\n\n\
                     Config: {} (override with $WORKSPACE_RESOLVER_CONFIG)",
                    config_path().display()
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(exit::BAD_CONFIG);
            }
        }
    }

    // --probe tests a config Settings is about to save with set-config, so it
    // applies the same strict rules. Probing a repaired copy could pass a
    // config that set-config then refuses.
    if let Some(name) = probe {
        let config = match load_strict() {
            Ok(c) => c,
            Err(e) => {
                print_probe_failure(0, &e);
                return ExitCode::from(exit::BAD_CONFIG);
            }
        };
        return match runtime() {
            Ok(runtime) => runtime.block_on(run_probe(&config, &name)),
            Err(code) => code,
        };
    }

    let (config, repairs) = match load() {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(exit::BAD_CONFIG);
        }
    };

    // --check is also the unit's ExecStartPre, so it accepts what the daemon
    // would run and warns about the repairs, rather than refusing them.
    if check_only {
        for warning in repairs.iter().chain(&config.warnings()) {
            eprintln!("warning: {warning}");
        }
        println!(
            "config OK: {} upstream(s), strategy {:?}, listening on {}",
            config.servers.len(),
            config.strategy,
            config
                .listen
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
        return ExitCode::SUCCESS;
    }

    match runtime() {
        Ok(runtime) => runtime.block_on(run(config, repairs)),
        Err(code) => code,
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, ExitCode> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            eprintln!("could not start the async runtime: {e}");
            ExitCode::FAILURE
        })
}

/// Read the config with the strict rules set-config applies. The error leaves
/// out the path: the probe's file is a temporary copy the user never sees.
fn load_strict() -> Result<Config, String> {
    let path = config_path();
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("cannot read the config: {e}"))?;
    Config::parse(&text)
}

/// The probe's answer on failure. JSON on stdout either way: the caller is a
/// settings page, not a person reading a terminal.
fn print_probe_failure(ms: u128, error: &str) {
    println!(
        "{{\"ok\":false,\"ms\":{ms},\"error\":{}}}",
        serde_json::to_string(error).unwrap_or_else(|_| "\"unknown\"".into())
    );
}

/// Read the config for running, with the repairs it needed. See
/// `Config::parse_for_running` for what is repaired and what still refuses.
fn load() -> Result<(Config, Vec<String>), String> {
    let path = config_path();
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Config::parse_for_running(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Resolve one name through the configured upstreams without binding anything.
///
/// This is the safety interlock for the whole feature: the settings app runs it
/// BEFORE pointing the system's DNS at us, so a configuration that cannot
/// actually resolve is caught while the old resolver is still in charge.
async fn run_probe(config: &Config, name: &str) -> ExitCode {
    let resolver = match server::probe_resolver(config) {
        Ok(r) => r,
        Err(e) => {
            print_probe_failure(
                0,
                &format!("could not build a resolver from this config: {e}"),
            );
            return ExitCode::from(exit::BAD_CONFIG);
        }
    };
    let started = Instant::now();
    match resolver
        .lookup_ip(format!("{}.", name.trim_end_matches('.')))
        .await
    {
        Ok(answer) => {
            let ips: Vec<String> = answer.iter().map(|ip| ip.to_string()).collect();
            println!(
                "{{\"ok\":true,\"ms\":{},\"addresses\":{}}}",
                started.elapsed().as_millis(),
                serde_json::to_string(&ips).unwrap_or_else(|_| "[]".into())
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_probe_failure(started.elapsed().as_millis(), &e.to_string());
            ExitCode::from(exit::PROBE_FAILED)
        }
    }
}

async fn run(config: Config, repairs: Vec<String>) -> ExitCode {
    for warning in repairs.iter().chain(&config.warnings()) {
        tracing::warn!("workspace-resolver: {warning}");
    }
    let handler = handler::Reloadable::new(match handler::build_catalog(&config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(exit::BAD_CONFIG);
        }
    });

    let mut server = match server::serve(&config, handler.clone()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(exit::CANNOT_BIND);
        }
    };

    // SIGHUP reloads; SIGTERM is systemd stopping us. No SIGHUP handler is not
    // fatal: serving is the job, reloading is a convenience — the select below
    // simply never wakes for it. (This used to retry the identical call and
    // panic on the second failure, which would have crash-looped a SYSTEM
    // service into its start limit and taken the machine's DNS with it.) With
    // the default disposition a `systemctl reload` then terminates the daemon
    // and Restart=on-failure brings it back, so reload degrades to restart.
    let mut hup = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "workspace-resolver: no SIGHUP handler; a reload will restart the daemon instead"
            );
            None
        }
    };
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot install a SIGTERM handler: {e}");
            return ExitCode::FAILURE;
        }
    };

    loop {
        tokio::select! {
            _ = async {
                match hup.as_mut() {
                    Some(hup) => { hup.recv().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                // A bad config on reload changes NOTHING. The running upstreams
                // keep serving: a resolver that fell back to "no upstreams"
                // because someone fat-fingered a file would take the machine's
                // name resolution down with it.
                match load().and_then(|(c, repairs)| {
                    handler::build_catalog(&c).map(|cat| (c, repairs, cat))
                }) {
                    Ok((new_config, repairs, catalog)) => {
                        handler.replace(catalog);
                        for warning in repairs.iter().chain(&new_config.warnings()) {
                            tracing::warn!("workspace-resolver: {warning}");
                        }
                        tracing::info!(
                            servers = new_config.servers.len(),
                            strategy = ?new_config.strategy,
                            "workspace-resolver: reloaded"
                        );
                    }
                    Err(e) => tracing::error!(
                        error = %e,
                        "workspace-resolver: reload refused; continuing with the previous config"
                    ),
                }
            }
            _ = term.recv() => {
                tracing::info!("workspace-resolver: SIGTERM; shutting down");
                return ExitCode::SUCCESS;
            }
            result = server.block_until_done() => {
                return match result {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        tracing::error!(error = %e, "workspace-resolver: server stopped");
                        ExitCode::FAILURE
                    }
                };
            }
        }
    }
}
