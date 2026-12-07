//! Link-quality probing.
//!
//! Discovers candidate paths and measures each. Uses `ping` rather than raw ICMP
//! sockets deliberately: raw sockets need CAP_NET_RAW, and the daemon must run
//! unprivileged as a systemd *user* unit (§1.1). `ping` is setuid and gives us
//! mdev, which is the jitter figure we actually gate on.

use std::net::Ipv4Addr;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tracing::debug;

use super::{LinkQuality, TransportKind};

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A path worth measuring: an interface plus the peer reachable over it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub kind: TransportKind,
    pub interface: String,
    pub peer: String,
}

/// Classify an interface name into a transport kind.
///
/// USB tethering appears as `usb0` or a predictable-name `enp*u*` — Phase 0 saw
/// both `enp0s20f0u2` and `enp0s20f0u1` across sessions, so **never cache the
/// interface name**; re-discover every time.
pub fn classify(iface: &str) -> TransportKind {
    if iface.starts_with("usb") || iface.starts_with("rndis") || iface.starts_with("ncm") {
        TransportKind::UsbTethering
    } else if iface.contains('u') && iface.starts_with("enp") && iface.rfind('u').is_some_and(|i| {
        // enp0s20f0u1 — a 'u' segment late in the name means USB-attached
        iface[i + 1..].chars().all(|c| c.is_ascii_digit()) && !iface[i + 1..].is_empty()
    }) {
        TransportKind::UsbTethering
    } else if iface.starts_with("wl") {
        TransportKind::Wifi
    } else if iface.starts_with("en") || iface.starts_with("eth") {
        TransportKind::Ethernet
    } else {
        TransportKind::None
    }
}

/// Find every path worth measuring.
///
/// Two sources, because neither alone is sufficient:
///
/// 1. **Default routes** give us a gateway per interface — the only target available
///    before any peer is known.
/// 2. **Interface subnets** let us target a *known peer address* directly, which is
///    what we actually care about.
///
/// (2) is not optional. Setting `ipv4.never-default` on the USB tether — necessary so
/// the laptop stops routing its internet through the phone — removes that interface's
/// default route, and a gateway-only implementation then loses sight of the USB path
/// entirely. Subnet matching keeps it visible.
pub async fn discover_with_peers(peers: &[std::net::IpAddr]) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();

    // A peer at a loopback address is reachable only through the USB tunnel — `adb reverse` maps our
    // port onto the phone's own 127.0.0.1, so a session whose remote address is loopback is by
    // definition riding the cable. Emitted explicitly because the rest of this function derives a
    // candidate's kind from the *local interface* in the routing table, and there is no interface that
    // says "cable": `lo` classifies as `None` and the probe would either skip the link or, worse,
    // attribute it to whichever ordinary interface happened to match. It reported "Ethernet" at
    // 0.055 ms, which is the right number under the wrong name — and a wrong name in a diagnostic is
    // how the next person reaches the wrong conclusion.
    if peers.iter().any(|p| p.is_loopback()) {
        out.push(Candidate {
            kind: TransportKind::UsbCable,
            interface: "lo".to_string(),
            peer: "127.0.0.1".to_string(),
        });
    }

    // interface -> (network, prefix_len) from link-scope routes
    let mut subnets: Vec<(String, Ipv4Addr, u32)> = Vec::new();
    if let Some(routes) = run("ip", &["-4", "-o", "route", "show"]).await {
        for line in routes.lines() {
            let toks: Vec<&str> = line.split_whitespace().collect();
            let Some(dev) = toks.iter().position(|t| *t == "dev").and_then(|i| toks.get(i + 1))
            else {
                continue;
            };
            if classify(dev) == TransportKind::None {
                continue;
            }
            // Gateway candidate, when one exists.
            if let Some(via) = toks.iter().position(|t| *t == "via").and_then(|i| toks.get(i + 1)) {
                if !out.iter().any(|c| c.interface == **dev) {
                    out.push(Candidate {
                        kind: classify(dev),
                        interface: dev.to_string(),
                        peer: via.to_string(),
                    });
                }
            }
            // Subnet, e.g. "192.168.15.0/24 dev enp0s20f0u1 proto kernel scope link ..."
            if let Some(first) = toks.first() {
                if let Some((net, plen)) = first.split_once('/') {
                    if let (Ok(n), Ok(p)) = (net.parse::<Ipv4Addr>(), plen.parse::<u32>()) {
                        subnets.push((dev.to_string(), n, p));
                    }
                }
            }
        }
    }

    // Prefer a real peer address on the matching interface over that interface's gateway.
    for p in peers {
        let std::net::IpAddr::V4(pv4) = p else { continue };
        for (dev, net, plen) in &subnets {
            if !same_subnet(*pv4, *net, *plen) {
                continue;
            }
            let kind = classify(dev);
            if kind == TransportKind::None {
                continue;
            }
            match out.iter_mut().find(|c| c.interface == *dev) {
                Some(existing) => existing.peer = pv4.to_string(),
                None => out.push(Candidate {
                    kind,
                    interface: dev.clone(),
                    peer: pv4.to_string(),
                }),
            }
        }
    }

    out.sort_by(|a, b| b.kind.cmp(&a.kind));
    debug!(?out, "discovered transport candidates");
    out
}

fn same_subnet(ip: Ipv4Addr, net: Ipv4Addr, prefix_len: u32) -> bool {
    if prefix_len == 0 || prefix_len > 32 {
        return false;
    }
    let mask = u32::MAX << (32 - prefix_len);
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

/// Gateway-only discovery, kept for callers with no peer knowledge yet.
pub async fn discover() -> Vec<Candidate> {
    discover_with_peers(&[]).await
}

async fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Measure one candidate. `count` packets at `interval_ms` spacing.
///
/// Defaults of 30 @ 20 ms are a deliberate compromise: enough samples for a
/// meaningful mdev, short enough (~0.6 s) to run on a timer without being felt.
pub async fn measure(c: &Candidate, count: u32, interval_ms: u32) -> Option<LinkQuality> {
    let interval = format!("{:.3}", interval_ms as f64 / 1000.0);
    let cnt = count.to_string();
    let out = run(
        "ping",
        &["-I", &c.interface, "-c", &cnt, "-i", &interval, "-W", "1", "-q", &c.peer],
    )
    .await?;

    // -q gives a two-line summary:
    //   "30 packets transmitted, 30 received, 0% packet loss, time 601ms"
    //   "rtt min/avg/max/mdev = 0.393/0.630/1.036/0.127 ms"
    let mut loss_pct = 100.0;
    let mut rtt_ms: Option<f64> = None;
    let mut jitter_ms: Option<f64> = None;

    for line in out.lines() {
        if line.contains("packet loss") {
            if let Some(seg) = line.split(',').find(|s| s.contains("packet loss")) {
                if let Some(pct) = seg.trim().split('%').next() {
                    loss_pct = pct.trim().parse().unwrap_or(100.0);
                }
            }
        } else if let Some(rest) = line.split('=').nth(1) {
            if line.contains("rtt") || line.contains("round-trip") {
                // "= 2.045/8.703/47.826/11.484 ms, pipe 3"
                //
                // The trailing ", pipe N" appears whenever ping has packets in flight,
                // i.e. exactly when the link is slow enough to be interesting. Trimming
                // only " ms" left "11.484 ms, pipe 3" as the 4th field, which failed to
                // parse, so the whole measurement was discarded and a healthy link was
                // reported as unmeasurable. Take the first four numeric tokens and
                // ignore whatever follows.
                let nums: Vec<f64> = rest
                    .split('/')
                    .filter_map(|tok| {
                        let t: String = tok
                            .trim()
                            .chars()
                            .take_while(|c| c.is_ascii_digit() || *c == '.')
                            .collect();
                        t.parse::<f64>().ok()
                    })
                    .collect();
                if nums.len() >= 4 {
                    rtt_ms = Some(nums[1]);
                    jitter_ms = Some(nums[3]);
                }
            }
        }
    }

    // A routed path whose peer does not answer keeps loss_pct (so we can say
    // "did not respond, 90% loss") but leaves rtt/jitter as None. That preserves
    // the difference between "slow" and "unmeasurable" for the reason strings.

    Some(LinkQuality {
        kind: c.kind,
        interface: c.interface.clone(),
        peer: c.peer.clone(),
        rtt_ms,
        jitter_ms,
        loss_pct,
        bandwidth_mbps: None, // set only by an explicit throughput test
        measured_at: now_secs(),
    })
}

/// Probe every candidate and return the measurements.
///
/// Sequential on purpose. There are only ever one to three routed interfaces, each
/// probe is bounded by `ping`'s own timing (~0.6 s at the defaults), and running
/// several `ping -I` processes at once on the same host measures contention rather
/// than the links. Cheap and honest beats parallel and noisy here.
pub async fn probe_all(count: u32, interval_ms: u32) -> Vec<LinkQuality> {
    probe_all_with_peers(count, interval_ms, &[]).await
}

/// Probe, preferring known peer addresses over route gateways.
pub async fn probe_all_with_peers(
    count: u32,
    interval_ms: u32,
    peers: &[std::net::IpAddr],
) -> Vec<LinkQuality> {
    let cands = discover_with_peers(peers).await;
    let mut out = Vec::new();
    for c in cands {
        if let Some(q) = measure(&c, count, interval_ms).await {
            out.push(q);
        }
    }
    out
}

/// Pick the best measured path: prefer the one that satisfies the most demanding
/// requirements, tie-broken by transport kind.
pub fn best(qualities: &[LinkQuality]) -> Option<&LinkQuality> {
    qualities
        .iter()
        .filter(|q| q.loss_pct < 100.0)
        .max_by(|a, b| {
            let score = |q: &LinkQuality| {
                let mut s = 0u8;
                if matches!(super::VIRTUAL_INPUT.evaluate(Some(q)), super::LinkVerdict::Ok) {
                    s += 4;
                }
                if matches!(super::MIRRORING.evaluate(Some(q)), super::LinkVerdict::Ok) {
                    s += 2;
                }
                if matches!(super::CONTROL_PLANE.evaluate(Some(q)), super::LinkVerdict::Ok) {
                    s += 1;
                }
                s
            };
            score(a)
                .cmp(&score(b))
                .then(a.kind.cmp(&b.kind))
                .then_with(|| {
                    // lower RTT wins; an unmeasurable RTT always loses
                    let av = a.rtt_ms.unwrap_or(f64::INFINITY);
                    let bv = b.rtt_ms.unwrap_or(f64::INFINITY);
                    bv.partial_cmp(&av).unwrap_or(std::cmp::Ordering::Equal)
                })
        })
}
