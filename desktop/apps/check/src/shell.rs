//! Which processes belong to the shell of Workspace, and their memory. The same rules as
//! `tools/workspace-monitor/lib/procs.js`, for the names only.

use std::fs;

use crate::io::Memory;

const NATIVE: [&str; 12] = [
    "workspace-core",
    "workspace-resolver",
    "workspace-scratch",
    "workspace-xsettings",
    "workspace-lock",
    "workspace-voice",
    "workspace-storage",
    "workspace-usage",
    "workspace-picker",
    "workspace-agent",
    "xwayland-satellite",
    "Xwayland",
];
const INTERPRETERS: [&str; 8] = [
    "sh", "bash", "dash", "zsh", "fish", "python3", "python", "node",
];
/// Programs that a person opened. Their memory is not that of the shell.
const OPENED: [&str; 3] = ["workspace-check", "workspace-monitor", "workspace-settings"];

/// What is known about one process.
#[derive(Default)]
struct Process {
    argv: Vec<String>,
    comm: String,
    parent_comm: String,
    parent_argv: Vec<String>,
    grandparent_argv: Vec<String>,
    unit: String,
    parent_unit: String,
    cgroup: String,
    forked: bool,
}

/// comm is cut to 15 bytes, such as "xwayland-satell".
fn native_by_comm(comm: &str) -> Option<&'static str> {
    (comm.len() >= 12).then(|| NATIVE.into_iter().find(|n| n.starts_with(comm)))?
}

/// Arguments that make the Core's program something other than the compositor. None for the
/// ones that belong to an AI workspace or a Magic Cursor request, not to the desktop.
fn core_helper(argv: &[String]) -> Option<Option<&'static str>> {
    match argv.get(1)?.split('=').next()? {
        "--workspace-icon-decode" => Some(Some("icon helper")),
        "--workspace-run-file" => Some(Some("file starter")),
        "--agent-worker" | "--magic-request" => Some(None),
        _ => None,
    }
}

fn in_agent_slice(cgroup: &str) -> bool {
    cgroup
        .lines()
        .filter_map(|l| l.strip_prefix("0::"))
        .any(|path| {
            path.trim().split('/').any(|part| {
                part.strip_prefix("workspaceagent")
                    .and_then(|p| p.strip_suffix(".slice"))
                    .is_some_and(|id| {
                        id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    })
            })
        })
}

fn has_flag(argv: &[String], flag: &str) -> bool {
    argv.iter().any(|a| a.split('=').next() == Some(flag))
}

/// Bridges of agent workspaces use the displays :40 to :103.
fn agent_display(argv: &[String]) -> bool {
    argv.iter()
        .filter_map(|a| a.strip_prefix(':')?.parse::<u32>().ok())
        .any(|n| (40..=103).contains(&n))
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The folder after `/lib/workspace/`, and what is after that.
fn payload(path: &str) -> Option<(&str, &str)> {
    let rest = &path[path.find("/lib/workspace/")? + "/lib/workspace/".len()..];
    Some(rest.split_once('/').unwrap_or((rest, "")))
}

/// The name of the part of the shell that a script of gjs belongs to.
fn script_part(script: &str) -> Option<&str> {
    let parts: Vec<&str> = script.split('/').collect();
    let n = parts.len();
    if n < 3 || !parts[n - 1].ends_with(".js") {
        return None;
    }
    let folder = parts[n - 2];
    let mut before = n - 3;
    if parts[before] == "tools" && before > 0 {
        before -= 1;
    }
    let installed = parts[before] == "workspace" && before > 0 && parts[before - 1] == "lib";
    let source = parts[before] == "desktop" && folder.starts_with("workspace-");
    (installed || source).then_some(folder)
}

/// The name of the part of the shell that a process is, or None when it is not part of it.
fn classify(p: &Process) -> Option<&str> {
    if in_agent_slice(&p.cgroup) {
        return None;
    }
    let exe = p.argv.first().map_or("", String::as_str);
    let name = base(exe);
    let native = NATIVE
        .into_iter()
        .find(|n| *n == name)
        .or_else(|| native_by_comm(&p.comm));
    if name == "exe" || native == Some("workspace-core") {
        if let Some(helper) = core_helper(&p.argv) {
            return helper;
        }
        // A child that has only just forked still has the command line of the compositor.
        if p.forked {
            return None;
        }
    }
    if let Some(native) = native {
        if native == "workspace-agent"
            && (has_flag(&p.argv, "--agent-web") || has_flag(&p.argv, "--agent-app"))
        {
            return None;
        }
        // The X11 bridge counts only for the desktop. Those of agent workspaces do not.
        let bridge = "workspace-xwayland.service";
        if native == "Xwayland"
            && (!p.parent_comm.starts_with("xwayland-satell")
                || agent_display(&p.argv)
                || agent_display(&p.parent_argv)
                || has_flag(&p.grandparent_argv, "--agent-worker")
                || (p.parent_unit != bridge && p.unit != bridge))
        {
            return None;
        }
        if native == "xwayland-satellite"
            && (agent_display(&p.argv)
                || has_flag(&p.parent_argv, "--agent-worker")
                || p.unit != bridge)
        {
            return None;
        }
        return Some(native);
    }
    if name == "gjs" || name.starts_with("gjs-") {
        return script_part(p.argv.iter().find(|a| a.ends_with(".js"))?);
    }
    let launched = if INTERPRETERS.contains(&name) {
        p.argv
            .iter()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .map_or("", String::as_str)
    } else {
        exe
    };
    if !launched.starts_with('/') || launched.contains([' ', '"', '\'']) {
        return None;
    }
    payload(launched)
        .map(|(folder, _)| folder)
        .filter(|f| !f.is_empty())
}

fn read(path: &str) -> String {
    fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn argv_of(pid: u32) -> Vec<String> {
    let raw = read(&format!("/proc/{pid}/cmdline"));
    let raw = raw.strip_suffix('\0').unwrap_or(&raw);
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split('\0').map(str::to_string).collect()
}

/// The parent of a process, and whether it has not started a program of its own yet.
fn parent_of(pid: u32) -> Option<(u32, bool)> {
    let stat = read(&format!("/proc/{pid}/stat"));
    let mut rest = stat[stat.rfind(')')? + 1..]
        .split_ascii_whitespace()
        .skip(1);
    let parent = rest.next()?.parse().ok()?;
    let flags: u64 = rest.nth(4)?.parse().ok()?;
    Some((parent, flags & 0x40 != 0))
}

/// The unit of a cgroup line, such as `workspace-bar.service`.
fn unit_of(cgroup: &str) -> String {
    let line = cgroup
        .lines()
        .find(|l| l.starts_with("0::"))
        .unwrap_or_default();
    base(line).to_string()
}

fn look(pid: u32) -> Option<Process> {
    let argv = argv_of(pid);
    let first = argv.first()?;
    let raw = argv.join(" ");
    let name = base(first);
    let mut p = Process::default();
    // Most processes need only their command line. This reads all of them.
    if !(NATIVE.contains(&name) || name == "exe" && core_helper(&argv).is_some()) {
        let ours = raw.contains("/lib/workspace/") || raw.contains("/desktop/");
        if !first.starts_with('/') {
            p.comm = read(&format!("/proc/{pid}/comm")).trim().to_string();
        }
        if !ours && native_by_comm(&p.comm).is_none() {
            return None;
        }
    }
    let (parent, forked) = parent_of(pid)?;
    p.forked = forked;
    p.parent_comm = read(&format!("/proc/{parent}/comm")).trim().to_string();
    p.cgroup = read(&format!("/proc/{pid}/cgroup"));
    p.unit = unit_of(&p.cgroup);
    let x11 = ["xwayland-satellite", "Xwayland"].contains(&name)
        || p.comm.starts_with("xwayland-satell")
        || p.comm == "Xwayland";
    if x11 {
        p.parent_argv = argv_of(parent);
        p.parent_unit = unit_of(&read(&format!("/proc/{parent}/cgroup")));
        if let Some((grandparent, _)) = parent_of(parent) {
            p.grandparent_argv = argv_of(grandparent);
        }
    }
    p.argv = argv;
    Some(p)
}

fn field(rollup: &str, name: &str) -> Option<u64> {
    rollup.lines().find_map(|line| {
        let rest = line.strip_prefix(name)?.strip_prefix(':')?;
        rest.trim().strip_suffix(" kB")?.trim().parse().ok()
    })
}

/// The memory of every program of the shell, without those that somebody opened.
pub fn memory() -> Vec<Option<Memory>> {
    let mut all = Vec::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(process) = look(pid) else { continue };
        if classify(&process).is_none_or(|name| OPENED.contains(&name)) {
            continue;
        }
        let rollup = read(&format!("/proc/{pid}/smaps_rollup"));
        all.push(field(&rollup, "Pss").map(|pss_kb| Memory {
            pss_kb,
            swap_pss_kb: field(&rollup, "SwapPss").unwrap_or(0),
        }));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(argv: &[&str], unit: &str, cgroup: &str) -> Option<String> {
        let p = Process {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            unit: unit.to_string(),
            cgroup: cgroup.to_string(),
            ..Process::default()
        };
        classify(&p).map(str::to_string)
    }

    #[test]
    fn what_belongs_to_the_shell() {
        let is = |argv: &[&str]| name(argv, "", "");
        assert_eq!(
            is(&["/usr/bin/workspace-core"]).as_deref(),
            Some("workspace-core")
        );
        assert_eq!(is(&["/proc/1/exe", "--agent-worker=2"]), None);
        assert_eq!(
            is(&["gjs", "-m", "/usr/lib/workspace/workspace-bar/bar.js"]).as_deref(),
            Some("workspace-bar")
        );
        let tool = "/home/a/src/desktop/tools/workspace-check/check.js";
        assert_eq!(is(&["gjs", "-m", tool]).as_deref(), Some("workspace-check"));
        assert_eq!(
            is(&["bash", "/usr/lib/workspace/session/run.sh"]).as_deref(),
            Some("session")
        );
        assert_eq!(is(&["/usr/bin/firefox"]), None);
        let slice = format!("0::/a/workspaceagent{}.slice/x", "0".repeat(32));
        assert_eq!(name(&["/usr/bin/workspace-core"], "", &slice), None);
        assert_eq!(
            name(
                &["/usr/bin/xwayland-satellite", ":12"],
                "workspace-xwayland.service",
                ""
            )
            .as_deref(),
            Some("xwayland-satellite")
        );
        assert_eq!(
            name(
                &["/usr/bin/xwayland-satellite", ":41"],
                "workspace-xwayland.service",
                ""
            ),
            None
        );
    }
}
