//! The computer and its BIOS, and the facts about the system for the top of the report.

use std::collections::HashMap;

use chrono::DateTime;
use serde_json::{Value, json};

use super::*;
use crate::io::Io;
use crate::js;

const MAKERS: [(&str, &str); 37] = [
    ("ASUS", "asus"),
    ("Lenovo", "lenovo"),
    ("Dell", "(dell|alienware)"),
    ("HP", "(hp|hewlett)"),
    ("Acer", "acer"),
    ("MSI", "(msi|micro-star)"),
    ("Gigabyte", "gigabyte"),
    ("ASRock", "asrock"),
    ("Framework", "framework"),
    ("TUXEDO", "tuxedo"),
    ("Schenker", "schenker"),
    ("Slimbook", "slimbook"),
    ("System76", "system76"),
    ("Razer", "razer"),
    ("Samsung", "samsung"),
    ("Microsoft", "microsoft"),
    ("Apple", "apple"),
    ("Valve", "valve"),
    ("Fujitsu", "fujitsu"),
    ("Toshiba", "(toshiba|dynabook)"),
    ("Huawei", "huawei"),
    ("HONOR", "honor"),
    ("LG", "lg"),
    ("Sony", "sony"),
    ("Google", "google"),
    ("Intel", "intel"),
    ("Medion", "medion"),
    ("Biostar", "biostar"),
    ("Supermicro", "supermicro"),
    ("GPD", "gpd"),
    ("AYANEO", "ayaneo"),
    ("Beelink", "(beelink|azw)"),
    ("Minisforum", "(minisforum|micro computer)"),
    ("Panasonic", "panasonic"),
    ("VirtualBox", "(innotek|oracle)"),
    ("QEMU", "qemu"),
    ("VMware", "vmware"),
];
pub const MAKER_NAMES: [&str; 37] = {
    let mut names = [""; 37];
    let mut i = 0;
    while i < 37 {
        names[i] = MAKERS[i].0;
        i += 1;
    }
    names
};

fn maker_of(name: &str) -> Option<&'static str> {
    static PATTERNS: std::sync::LazyLock<Vec<(regex::Regex, &'static str)>> =
        std::sync::LazyLock::new(|| {
            MAKERS
                .iter()
                .map(|(n, p)| (re(&format!("(?i-u)^(?:{p})")), *n))
                .collect()
        });
    PATTERNS
        .iter()
        .find(|(p, _)| p.is_match(name))
        .map(|(_, n)| *n)
}

/// What the BIOS tells and how it is set, as far as Linux shows it to everybody.
pub fn firmware(io: &dyn Io) -> Outcome {
    // What a maker leaves in when nobody filled in the name.
    let empty = regex!(
        r"(?i)^(to be filled|system product|system version|default string|not applicable|not specified|none|o\.?e\.?m\.?|invalid|undefined|x\.x$|1\.0$|[^0-9A-Za-z_]*$)"
    );
    let dmi = |file: &str| {
        let text = line(io, &format!("/sys/class/dmi/id/{file}"))?;
        // Lenovo writes "N24ET76W (1.51 )".
        (!text.is_empty() && !empty.is_match(&text)).then(|| text.replacen(" )", ")", 1))
    };
    let maker = |file: &str| maker_of(&dmi(file).unwrap_or_default());
    let uefi = !io.list("/sys/firmware/efi").is_empty();
    let setting = |path: &str| line(io, path);
    let date = dmi("bios_date").unwrap_or_default();
    let date = regex!(r"^([01][0-9])/([0-3][0-9])/(20[0-9][0-9])$")
        .captures(&date)
        .map(|d| format!("{}-{}-{}", &d[3], &d[1], &d[2]));
    // The largest window into the memory of a graphics card. 256 MB without "Resizable BAR".
    let mut windows = Vec::new();
    for card in io.list("/sys/class/drm") {
        if !card
            .strip_prefix("card")
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let resource = io
            .read(&format!("/sys/class/drm/{card}/device/resource"))
            .unwrap_or_default();
        for l in resource.split('\n') {
            let mut numbers = l.split(' ').map(js::parse);
            let (from, to) = (numbers.next().flatten(), numbers.next().flatten());
            if let (Some(from), Some(to)) = (from, to)
                && to > from
            {
                windows.push((to - from + 1.0) / 1_048_576.0);
            }
        }
    }
    let largest = windows.into_iter().reduce(f64::max);
    let (board_maker, board) = (maker("board_vendor"), dmi("board_name"));
    // Lenovo writes a number where the others have the name.
    let model = if maker("sys_vendor") == Some("Lenovo") {
        dmi("product_version")
    } else {
        dmi("product_name")
    };
    let maker_name = maker("sys_vendor").or(board_maker);
    let bios = dmi("bios_version");
    // Four bytes come first. The fifth says whether it is on.
    let secure_boot = if uefi {
        io.read("/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c")
            .and_then(|v| v.chars().nth(4))
            .and_then(|c| match c as u32 {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            })
    } else {
        Some(false)
    };
    let tpm = setting("/sys/class/tpm/tpm0/tpm_version_major")
        .and_then(|t| js::parse(&t))
        .filter(|v| *v != 0.0);
    let virtualization = io.list("/dev").iter().any(|n| n == "kvm");
    let iommu = !io.list("/sys/kernel/iommu_groups").is_empty();
    let sleep = setting("/sys/power/mem_sleep").and_then(|t| {
        regex!(r"\[([0-9A-Za-z_]+)\]")
            .captures(&t)
            .map(|c| c[1].to_string())
    });
    let data = json!({
        "maker": maker_name, "model": model, "board_maker": board_maker, "board": board,
        "bios": bios, "bios_date": date, "uefi": uefi, "secure_boot": secure_boot,
        "tpm": tpm.map(js::number), "virtualization": virtualization, "iommu": iommu,
        "threads": setting("/sys/devices/system/cpu/smt/control"), "sleep": sleep,
        "largest_bar_mb": largest.map(js::number),
    });
    let name = match &model {
        Some(model) => full_name(maker_name, Some(model)),
        None => {
            full_name(board_maker, board.as_deref()).or_else(|| board_maker.map(str::to_string))
        }
    }
    .filter(|n| !n.is_empty());
    if name.is_none() && bios.is_none() {
        return missing("This computer does not tell its model", data);
    }
    let flag = |words: &str, on: Option<bool>| {
        on.map(|on| format!("{words} {}", if on { "on" } else { "off" }))
            .unwrap_or_default()
    };
    let bios_text = bios.as_ref().map(|b| {
        let from = date
            .as_ref()
            .map(|d| format!(" from {d}"))
            .unwrap_or_default();
        format!("BIOS {b}{from}")
    });
    let parts = [
        name.unwrap_or_default(),
        bios_text.unwrap_or_default(),
        if uefi {
            "UEFI"
        } else {
            "started the old way, without UEFI"
        }
        .into(),
        if uefi {
            flag("Secure Boot", secure_boot)
        } else {
            String::new()
        },
        if largest.is_some_and(|l| l > 256.0) {
            "Resizable BAR on".into()
        } else {
            String::new()
        },
        tpm.map(|t| format!("TPM {t}")).unwrap_or_default(),
        flag("virtualization", Some(virtualization)),
    ];
    works(join(", ", parts.iter().map(String::as_str)), data)
}

/// The day the packages of this computer are from. A rolling distribution has no version, so this
/// is what tells an April system from one in May. openSUSE Tumbleweed and NixOS have the day in
/// their version. pacman gives its lists the time the server made them. The others have a
/// version, and here comes the day a package last changed.
fn packages_day(io: &dyn Io, version: Option<&str>) -> Option<String> {
    let nixos = io
        .read("/run/current-system/nixos-version")
        .unwrap_or_default();
    let stamp = format!("{} {nixos}", version.unwrap_or("undefined"));
    if let Some(s) = regex!(r"(20[0-9][0-9])([01][0-9])([0-3][0-9])").captures(&stamp) {
        return Some(format!("{}-{}-{}", &s[1], &s[2], &s[3]));
    }
    let lists = |dir: &str, wanted: fn(&str) -> bool| {
        io.list(dir)
            .into_iter()
            .filter(|n| wanted(n))
            .map(|n| format!("{dir}/{n}"))
            .collect::<Vec<_>>()
    };
    let time = [
        lists("/var/lib/pacman/sync", |n| n.ends_with(".db")),
        vec!["/var/lib/dpkg/status".into()],
        lists("/usr/lib/sysimage/rpm", |n| {
            n == "rpmdb.sqlite" || n == "Packages.db"
        }),
    ]
    .iter()
    .map(|files| {
        files
            .iter()
            .map(|f| io.changed(f).unwrap_or(0))
            .max()
            .unwrap_or(0)
    })
    .find(|t| *t > 0)?;
    DateTime::from_timestamp(i64::try_from(time).ok()?, 0).map(|d| d.format("%Y-%m-%d").to_string())
}

/// Where the source folder is in the history: its last commit, and what the window says about it.
fn source_of(io: &dyn Io) -> (Option<String>, Value) {
    let git = |args: &[&str]| {
        let mut argv = vec!["git", "--no-optional-locks", "-C", io.root()];
        argv.extend_from_slice(args);
        let out = io.run(&argv, 1500);
        out.ok.then(|| out.stdout.trim().to_string())
    };
    let last = git(&["log", "-1", "--format=%h %cs"]);
    let number = git(&["rev-list", "--count", "HEAD"]);
    let changed =
        git(&["status", "--porcelain", "--untracked-files=no", "."]).is_some_and(|s| !s.is_empty());
    let mut fields = last.as_deref().unwrap_or_default().split(' ');
    let (commit, day) = (fields.next().filter(|c| !c.is_empty()), fields.next());
    match commit {
        Some(commit) => {
            let number = number
                .and_then(|n| js::parse(&n))
                .filter(|n| *n != 0.0)
                .map(js::number);
            let commit = format!("{commit}{}", if changed { "-dirty" } else { "" });
            (
                Some(commit),
                json!({ "day": day, "number": number, "changed": changed }),
            )
        }
        None => (None, Value::Null),
    }
}

/// `KEY=value` lines, such as those of /etc/os-release.
fn pairs(text: Option<String>) -> HashMap<String, String> {
    text.unwrap_or_default()
        .split('\n')
        .filter_map(|l| {
            let c = regex!(r"^([0-9A-Za-z_]+)=(.*)$").captures(l)?;
            let value = &c[2];
            let quote = value.chars().next().filter(|q| matches!(q, '"' | '\''));
            let value = match quote {
                Some(q) if value.len() >= 2 && value.ends_with(q) => &value[1..value.len() - 1],
                _ => value,
            };
            Some((c[1].to_string(), value.to_string()))
        })
        .collect()
}

/// Version, system and processor, for the top of the report.
pub fn system(io: &dyn Io) -> Value {
    let os = pairs(io.read("/etc/os-release"));
    let cpu = io.read("/proc/cpuinfo").unwrap_or_default();
    let values = |key: &str| {
        let pattern = re(&format!(r"(?m)^{key}\s*: *(.*)$"));
        pattern
            .captures_iter(&cpu)
            .map(|c| c[1].to_string())
            .collect::<Vec<_>>()
    };
    let physical = values("physical id");
    let core = values("core id");
    let mut cores: Vec<String> = physical
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{p} {}", core.get(i).map_or("undefined", String::as_str)))
        .collect();
    cores.sort();
    cores.dedup();
    let threads = values("processor").len();
    let root = io.root();
    let install = if root.starts_with("/usr/") {
        "package"
    } else if root.ends_with("/.local/lib/workspace") {
        "home"
    } else {
        "source"
    };
    let info = pairs(io.read(&format!("{root}/BUILD-INFO")));
    let version = info.get("version");
    let (commit, build) = match version.is_none_or(String::is_empty) && install == "source" {
        true => source_of(io),
        false => (None, Value::Null),
    };
    let built = info
        .get("built")
        .filter(|b| regex!(r"^20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]").is_match(b));
    let build = match (build.is_null(), built) {
        (false, _) => build,
        (true, Some(built)) => json!({ "day": built[..10] }),
        (true, None) => Value::Null,
    };
    let (gtk, gjs) = io.versions();
    let pipewire = io.run(&["pipewire", "--version"], 1500).stdout;
    let pipewire = regex!(r"(?m)libpipewire ([0-9.]+)$")
        .captures(&pipewire)
        .map(|c| c[1].to_string());
    let systemd = io.run(&["systemctl", "--version"], 1500).stdout;
    let systemd = regex!(r"^systemd ([0-9]+)")
        .captures(&systemd)
        .map(|c| c[1].to_string());
    let memory = io.read("/proc/meminfo").unwrap_or_default();
    let memory = regex!(r"MemTotal:\s*([0-9]+)")
        .captures(&memory)
        .and_then(|c| js::parse(&c[1]))
        .unwrap_or(0.0);
    let owner = io.owner();
    json!({
        "workspace": version.cloned().or(commit),
        "install": install,
        // For the window alone, like the name.
        "build": build,
        // So that the report can leave them out.
        "owner": { "people": owner.people, "host": owner.host },
        // The name is for the window. The report takes only the ID.
        "name": os.get("PRETTY_NAME").or(os.get("NAME")),
        "distribution": os.get("ID"),
        "distribution_version": os.get("VERSION_ID").or(os.get("BUILD_ID")),
        "packages": packages_day(io, os.get("VERSION_ID").map(String::as_str)),
        "versions": { "gtk": gtk, "gjs": gjs, "pipewire": pipewire, "systemd": systemd },
        "kernel": line(io, "/proc/sys/kernel/osrelease"),
        "processor": values("model name").first().map(|p| p.trim().to_string()),
        "cores": if cores.is_empty() { threads } else { cores.len() },
        "threads": threads,
        "memory_gb": js::number((memory / 1_048_576.0).round()),
    })
}
