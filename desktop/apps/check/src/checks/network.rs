//! The network adapters, the router and the internet.

use serde_json::{Map, Value, json};

use super::*;
use crate::io::Io;
use crate::js;

/// Three name services that everybody can ask. The check opens a connection to each and sends
/// nothing.
pub const SERVERS: [(&str, &str); 3] = [
    ("Cloudflare", "1.1.1.1"),
    ("Quad9", "9.9.9.9"),
    ("Google", "8.8.8.8"),
];
const NAMES: &str = "Cloudflare, Quad9 and Google";

/// The address of the router, from the way into the internet with the lowest cost.
fn router_of(io: &dyn Io) -> Option<String> {
    let routes = io.read("/proc/net/route").unwrap_or_default();
    let mut ways: Vec<(f64, &str)> = routes
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_ascii_whitespace().collect();
            let (to, via, flags) = (
                *f.get(1)?,
                *f.get(2)?,
                u32::from_str_radix(f.get(3)?, 16).ok()?,
            );
            let good = to == "00000000"
                && flags & 2 != 0
                && via.len() == 8
                && via.bytes().all(|b| b.is_ascii_hexdigit());
            good.then(|| (f.get(6).and_then(|m| js::parse(m)).unwrap_or(f64::MAX), via))
        })
        .collect();
    ways.sort_by(|a, b| a.0.total_cmp(&b.0));
    let via = ways.first()?.1;
    // The bytes stand the other way around.
    let bytes: Vec<String> = (0..4)
        .rev()
        .filter_map(|i| u8::from_str_radix(&via[2 * i..2 * i + 2], 16).ok())
        .map(|b| b.to_string())
        .collect();
    Some(bytes.join("."))
}

/// The servers that look up names. A program on this computer can pass the questions on to them.
fn name_servers(io: &dyn Io) -> Value {
    let of = |path: &str| {
        let text = io.read(path).unwrap_or_default();
        regex!(r"(?m)^nameserver\s+(\S{1,60})")
            .captures_iter(&text)
            .map(|c| c[1].to_string())
            .collect::<Vec<_>>()
    };
    let asked = of("/etc/resolv.conf");
    let local = |a: &String| a.starts_with("127.") || a == "::1";
    let behind = if !asked.is_empty() && asked.iter().all(local) {
        of("/run/systemd/resolve/resolv.conf")
    } else {
        Vec::new()
    };
    match behind.is_empty() {
        false => json!({ "servers": behind, "through": asked[0] }),
        true => json!({ "servers": asked, "through": null }),
    }
}

struct Adapter {
    name: String,
    kind: &'static str,
    driver: String,
    up: bool,
    mbits: Option<f64>,
}

pub fn network(io: &dyn Io) -> Outcome {
    let found: Vec<Adapter> = io
        .list("/sys/class/net")
        .into_iter()
        .filter_map(|name| {
            let dir = format!("/sys/class/net/{name}");
            let driver = base(io.link(&format!("{dir}/device/driver")))?;
            let wifi = io
                .list(&dir)
                .iter()
                .any(|f| f == "wireless" || f == "phy80211");
            let up = line(io, &format!("{dir}/operstate")).as_deref() == Some("up");
            let speed = io
                .read(&format!("{dir}/speed"))
                .map_or(Some(0.0), |s| js::parse(&s));
            let mbits = speed.filter(|s| *s > 0.0);
            Some(Adapter {
                name,
                kind: if wifi { "wifi" } else { "cable" },
                driver,
                up,
                mbits,
            })
        })
        .collect();
    let adapters: Vec<Value> = found
        .iter()
        .map(|a| json!({ "kind": a.kind, "driver": a.driver, "up": a.up }))
        .collect();
    // A network card that no driver took. PCI class 02 is network.
    let undriven = io
        .list("/sys/bus/pci/devices")
        .iter()
        .map(|n| format!("/sys/bus/pci/devices/{n}"))
        .filter(|dir| {
            io.read(&format!("{dir}/class"))
                .is_some_and(|c| c.starts_with("0x02"))
                && io.link(&format!("{dir}/driver")).is_none()
        })
        .count() as i64;
    let address = router_of(io);
    let servers: Vec<&str> = SERVERS.iter().map(|(_, a)| *a).collect();
    // The time until each server answers in milliseconds, and until the router does.
    let (net, router_ms) = std::thread::scope(|scope| {
        let router = scope.spawn(|| address.as_deref().and_then(|a| io.answers(a)));
        (io.internet(&servers), router.join().ok().flatten())
    });
    let answered: Vec<f64> = net.times.iter().filter_map(|t| *t).collect();
    let online = net.ipv6 || !answered.is_empty();
    // A router can keep quiet and still be there. Then the computer knows its hardware address.
    let there = router_ms.is_some()
        || io
            .read("/proc/net/arp")
            .unwrap_or_default()
            .lines()
            .any(|l| {
                let mut f = l.split_ascii_whitespace();
                let (ip, flags) = (f.next(), f.nth(1));
                ip == address.as_deref() && ip.is_some() && flags == Some("0x2")
            });
    let router = address.as_ref().map(|_| there);
    let fastest = answered.iter().copied().reduce(f64::min);
    let times: Map<String, Value> = SERVERS
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            (
                name.to_string(),
                net.times
                    .get(i)
                    .copied()
                    .flatten()
                    .map_or(Value::Null, js::number),
            )
        })
        .collect();
    let local_adapters: Vec<Value> = found
        .iter()
        .map(|a| json!({ "name": a.name, "kind": a.kind, "driver": a.driver, "up": a.up, "mbits": a.mbits.map(js::number) }))
        .collect();
    let data = json!({
        "adapters": adapters, "undriven": undriven, "router": router, "router_ms": router_ms.map(js::number),
        "answered": answered.len(), "fastest_ms": fastest.map(js::number), "ipv6": net.ipv6, "names": net.names,
        "local": { "adapters": local_adapters, "router": address, "dns": name_servers(io), "names_ms": net.names_ms.map(js::number), "servers": times },
    });
    let text = found
        .iter()
        .map(|a| {
            format!(
                "{}, driver {}",
                if a.kind == "wifi" { "Wi-Fi" } else { "Cable" },
                a.driver
            )
        })
        .collect::<Vec<_>>()
        .join(". ");
    if undriven > 0 {
        return problem(
            format!("{} without a driver", count(undriven, "network card")),
            text,
            "Look for its driver in the packages of your distribution",
            data,
            "",
        );
    }
    if !online {
        if found.is_empty() {
            return missing("No network adapter", data);
        }
        if !found.iter().any(|a| a.up) {
            return untested_with(
                format!("{text}. Not connected, so the internet could not be tested"),
                data,
            );
        }
        // This computer does its part. The router, the provider or a firewall does not.
        if router == Some(true) {
            let after = router_ms.map_or(String::new(), |ms| {
                format!(" after {} ms", ms.round().max(1.0))
            });
            let why = format!(
                "The router answers{after}, so the network of this computer works. {NAMES} do not answer"
            );
            let mut result = untested_with(format!("No internet behind the router. {why}"), data);
            result.headline = Some("No internet behind the router".into());
            result.more = Some(why);
            return result;
        }
        if address.is_some() {
            return problem(
                "The router does not answer",
                format!(
                    "The computer is connected to a network, but neither the router nor {NAMES} answer"
                ),
                "Look at the router and the network settings, then check again",
                data,
                "",
            );
        }
        return problem(
            "No connection to the internet",
            format!(
                "The computer is connected to a network without a router, and {NAMES} do not answer"
            ),
            "Look at the network settings, then check again",
            data,
            "",
        );
    }
    if !net.names {
        return problem(
            "Websites cannot be found by name",
            "The internet answers, but the service that looks up names (DNS) does not",
            "Restart the router, or enter another DNS server in the network settings",
            data,
            "",
        );
    }
    let before = if text.is_empty() {
        String::new()
    } else {
        format!("{text}. ")
    };
    let Some(fastest) = fastest else {
        return works(format!("{before}Only the servers with IPv6 answer"), data);
    };
    let ipv6 = if net.ipv6 { "works" } else { "gives no answer" };
    works(
        format!(
            "{before}{} of {} servers answered ({NAMES}), the first after {} ms. IPv6 {ipv6}",
            answered.len(),
            net.times.len(),
            fastest.round()
        ),
        data,
    )
}
