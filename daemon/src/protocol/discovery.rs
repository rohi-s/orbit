//! UDP discovery, and the TCP/TLS listener.
//!
//! The handshake shape was validated against a real implementation before we chose
//! it (§1.3), including the one non-obvious part: **the roles invert.** The device
//! that announces over UDP becomes the TLS *server* on the connection that comes
//! back to it. Getting that backwards produces
//! `SSLException: Unable to parse TLS packet header`, which is exactly what the
//! probe hit before this was understood.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tracing::{debug, info, warn};

use super::{tls, DeviceType, Identity, Packet, PORT, PROTOCOL_VERSION};

/// Build our identity packet, embedding the capability manifest (§3.1).
/// Laptop or desktop, decided by whether this machine has a battery.
///
/// This was `DeviceType::Laptop`, unconditionally, and it stayed invisible for as long as the daemon
/// only ever ran on a laptop. The day a second instance started on the hub, that machine announced
/// itself to the phone **as a laptop** — so the app showed two entries that both looked like the
/// laptop, and when the phone attached to the wrong one the symptom was "my laptop link is broken"
/// rather than "I am talking to the other machine". See GOTCHAS.
///
/// A battery under `/sys/class/power_supply` is the same signal `plugin/battery.rs` already leans on,
/// where its absence is described as "expected on a desktop, unexpected on a laptop". Using one fact
/// for both keeps them from ever disagreeing. Chassis type from DMI would be more direct and is less
/// reliable in practice — plenty of machines report `Other`.
///
/// `Desktop` on an unreadable `/sys` is the safer wrong answer: a desktop that is really a laptop
/// costs a wrong icon, whereas the reverse is what caused the outage.
fn local_device_type() -> DeviceType {
    let has_battery = std::fs::read_dir("/sys/class/power_supply")
        .map(|entries| {
            entries.flatten().any(|e| {
                std::fs::read_to_string(e.path().join("type"))
                    .map(|t| t.trim() == "Battery")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if has_battery {
        DeviceType::Laptop
    } else {
        DeviceType::Desktop
    }
}

pub fn build_identity(
    device_id: &str,
    caps: &crate::capability::LaptopManifest,
    plugins: Vec<String>,
) -> Identity {
    Identity {
        device_id: device_id.to_string(),
        device_name: super::device_name(),
        device_type: local_device_type(),
        protocol_version: PROTOCOL_VERSION,
        tcp_port: PORT,
        capabilities: serde_json::to_value(caps).unwrap_or(serde_json::Value::Null),
        plugins,
        addresses: Vec::new(), // filled by `with_local_addresses`
    }
}

/// How long each step of a handshake may take before the connection is abandoned.
///
/// Generous — a phone on a poor link doing an RSA handshake is not fast — but finite. Every step of
/// accepting a peer now has a deadline, because the failure mode without one is silent: the socket
/// stays `ESTABLISHED`, the task stays alive, and nothing anywhere reports a problem.
pub const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Attach our own IPv4 addresses so the peer can reach and measure us on any subnet.
pub async fn with_local_addresses(mut id: Identity) -> Identity {
    // Collected with their interface kind so they can be ordered before being advertised.
    let mut found: Vec<(crate::transport::TransportKind, String)> = Vec::new();
    if let Ok(out) = tokio::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .await
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.contains(" lo ") {
                continue;
            }
            let toks: Vec<&str> = line.split_whitespace().collect();
            // `ip -4 -o addr show` prints "<idx>: <iface> inet <cidr> ...", so the interface name is
            // the second token. It is needed because the *order* of these addresses is what the peer
            // tries them in.
            let iface = toks.get(1).copied().unwrap_or("");
            if let Some(i) = toks.iter().position(|t| *t == "inet") {
                if let Some(cidr) = toks.get(i + 1) {
                    if let Some(ip) = cidr.split('/').next() {
                        found.push((crate::transport::probe::classify(iface), ip.to_string()));
                    }
                }
            }
        }
    }

    // The USB cable, if one is carrying a tunnel right now. Prepended as a candidate rather than
    // handled as a separate mechanism: the peer already tries advertised addresses in order, and this
    // daemon already orders them by preference, so a cable is just the best entry in a list that
    // something else already knows how to walk.
    //
    // Only while a tunnel actually exists. `127.0.0.1` means the *peer's* loopback, so to any device not
    // on the other end of the tunnel it is a refused connection and a wasted attempt before it moves to
    // the next address — cheap, but not free, and there is no reason to spend it.
    if let Some(serial) = crate::transport::usb::tunnelled_device(crate::protocol::PORT).await {
        tracing::debug!(serial, "advertising the USB cable as a route");
        found.push((
            crate::transport::TransportKind::UsbCable,
            crate::transport::usb::TUNNEL_ADDR.to_string(),
        ));
    }

    id.addresses = order_by_preference(found);
    id
}

/// Put advertised addresses in the order a peer should try them: best path first.
///
/// The peer connects back to the first address that works, so this list is a *preference order*, not a
/// set — and it used to be whatever order `ip -4 -o addr show` happened to print. Observed live: the
/// phone sat on Wi-Fi at 3.25 ms while USB tethering at 0.73 ms went completely unused, purely because
/// Wi-Fi appeared first.
///
/// The sort is stable, so several addresses of the same kind keep their original relative order instead
/// of being shuffled between announcements — a peer that has learned an address should keep finding it
/// in the same place.
fn order_by_preference(mut found: Vec<(crate::transport::TransportKind, String)>) -> Vec<String> {
    found.sort_by_key(|(kind, _)| std::cmp::Reverse(kind.preference()));
    found.into_iter().map(|(_, ip)| ip).collect()
}

/// Every broadcast address we should announce to.
///
/// Discovered from the live interface list rather than hardcoded, for two measured
/// reasons: the USB tethering interface is renamed unpredictably between sessions
/// (`enp0s20f0u1` → `enp0s20f0u2`), and on a segmented network the phone may only be
/// reachable on one of several subnets.
pub async fn broadcast_targets() -> Vec<SocketAddr> {
    let mut out = Vec::new();
    let Ok(ifaces) = tokio::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .await
    else {
        return out;
    };
    let text = String::from_utf8_lossy(&ifaces.stdout);
    for line in text.lines() {
        // "3: enp0s31f6    inet 192.168.1.101/24 brd 192.168.1.255 scope global ..."
        let toks: Vec<&str> = line.split_whitespace().collect();
        if let Some(i) = toks.iter().position(|t| *t == "brd") {
            if let Some(brd) = toks.get(i + 1) {
                if let Ok(ip) = brd.parse::<Ipv4Addr>() {
                    out.push(SocketAddr::new(IpAddr::V4(ip), PORT));
                }
            }
        }
    }
    if out.is_empty() {
        out.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), PORT));
    }
    out
}

/// Announce ourselves once on every broadcast address.
pub async fn announce(identity: &Identity) -> std::io::Result<usize> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    sock.set_broadcast(true)?;
    // Broadcast a SLIM identity: enough to connect, and nothing more.
    //
    // The full capability manifest is 820 bytes of codec matrix, sensor list and compositor
    // detail. Two reasons not to shout it across the LAN every minute:
    //
    // * **Traffic.** At a 60 s interval over two interfaces the full identity is ~120 KiB/hour of
    //   broadcast. The slim one is roughly a fifth of that, and §4 makes idle cost something this
    //   project is supposed to care about rather than wave away.
    // * **Disclosure.** A broadcast is readable by anything on the network, and the manifest
    //   describes this machine's hardware in detail. On a home LAN that is harmless; on office
    //   Wi-Fi it is needlessly chatty about a laptop nobody asked about.
    //
    // Nothing is lost: §3.1 wants the structured manifest *in the identity packet*, and it still
    // is — over TLS, immediately after the handshake, where the peer is authenticated and the
    // cost is paid once per connection rather than continuously.
    let pkt = Packet::Identity(slim(identity));
    let line = pkt.to_line().map_err(std::io::Error::other)?;
    let mut sent = 0;
    for t in broadcast_targets().await {
        match sock.send_to(line.as_bytes(), t).await {
            Ok(_) => {
                debug!(target = %t, "announced");
                sent += 1;
            }
            Err(e) => debug!(target = %t, "announce failed: {e}"),
        }
    }
    Ok(sent)
}

/// Announce straight to addresses we already know, alongside the broadcast.
///
/// This exists because **broadcast is the least reliable way to reach a phone on Wi-Fi.** A Wi-Fi client
/// in power save asks the access point to buffer its traffic and wakes on a schedule; unicast frames are
/// delivered when it wakes, but broadcast and multicast are routinely dropped rather than buffered — and
/// Android leans on that hard for battery. Over USB tethering there is no power save at all, so the same
/// broadcast that always lands on `usb0` can silently never arrive over Wi-Fi. That asymmetry is exactly
/// "it works with the cable and not without it", and no amount of announcing more often fixes it.
///
/// A unicast datagram to a known address does not have that problem, so once a peer has ever connected we
/// stop relying on broadcast to find it again.
///
/// Returns how many were reached. Failures are per-address and non-fatal: an address on a subnet this
/// machine has since left will fail immediately, which is correct and uninteresting.
pub async fn announce_unicast(identity: &Identity, addrs: &[IpAddr]) -> usize {
    if addrs.is_empty() {
        return 0;
    }
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else { return 0 };
    let Ok(line) = Packet::Identity(slim(identity)).to_line() else { return 0 };
    let mut sent = 0;
    for ip in addrs {
        match sock.send_to(line.as_bytes(), SocketAddr::new(*ip, PORT)).await {
            Ok(_) => sent += 1,
            Err(e) => debug!(%ip, "unicast announce failed: {e}"),
        }
    }
    sent
}

/// The IPv4 networks this machine is directly on, as (network, prefix length).
///
/// Parsed from the same `ip -4 -o addr show` output as [`broadcast_targets`], for the same reason: the
/// tethering interface is renamed between sessions, so anything hardcoded goes stale.
pub async fn local_subnets() -> Vec<(Ipv4Addr, u8)> {
    let mut out = Vec::new();
    let Ok(o) = tokio::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .await
    else {
        return out;
    };
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        // "3: enp0s31f6    inet 192.168.1.101/24 brd 192.168.1.255 scope global ..."
        let toks: Vec<&str> = line.split_whitespace().collect();
        let Some(i) = toks.iter().position(|t| *t == "inet") else { continue };
        let Some(cidr) = toks.get(i + 1) else { continue };
        let Some((ip, pfx)) = cidr.split_once('/') else { continue };
        let (Ok(ip), Ok(pfx)) = (ip.parse::<Ipv4Addr>(), pfx.parse::<u8>()) else { continue };
        if ip.is_loopback() || pfx > 32 {
            continue;
        }
        out.push((mask_to_network(ip, pfx), pfx));
    }
    out
}

fn mask_to_network(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    // A /0 would shift by 32, which is undefined for u32; it also means "everything", which is never a
    // subnet we want to claim membership of.
    let mask: u32 = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32)) };
    Ipv4Addr::from(u32::from(ip) & mask)
}

/// Whether `ip` is on one of `nets`, i.e. reachable without leaving this link.
pub fn on_a_local_subnet(ip: IpAddr, nets: &[(Ipv4Addr, u8)]) -> bool {
    let IpAddr::V4(v4) = ip else { return false };
    nets.iter().any(|(net, pfx)| mask_to_network(v4, *pfx) == *net)
}

/// Keep only the addresses we could reach on a directly attached network.
///
/// A phone advertises every address it has, including its **mobile** one — a carrier-NAT address such as
/// `100.x.y.z` that this laptop has no local route to. Unicasting there does not reach the phone: the
/// datagram follows the default route toward the public internet, carrying this machine's name and its
/// full list of local addresses to whatever is at that address inside the carrier's network. Useless and
/// needlessly talkative, and it was visible in a packet capture rather than in any code.
///
/// So membership of a local subnet is the test, not privateness: `100.64.0.0/10` is not a public range
/// either, and filtering on "is it private" would have kept exactly the address that caused the problem.
pub async fn reachable_locally(addrs: &[IpAddr]) -> Vec<IpAddr> {
    let nets = local_subnets().await;
    addrs
        .iter()
        .copied()
        .filter(|ip| on_a_local_subnet(*ip, &nets))
        .collect()
}

/// The most recent `keep` addresses, newest first, without duplicates.
///
/// Bounded because a laptop that moves between networks accumulates addresses for ever, and every one of
/// them costs a datagram on every announce. Newest-first because the current subnet is the one worth
/// spending packets on; the older entries are kept only because a phone may come back to a network we saw
/// it on before.
pub fn recent_addrs(seen: &[IpAddr], keep: usize) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for ip in seen.iter().rev() {
        if !out.contains(ip) {
            out.push(*ip);
        }
        if out.len() >= keep {
            break;
        }
    }
    out
}

/// Answer one peer's broadcast with a unicast announce, so a phone does not have to wait to be told.
///
/// Discovery was passive in one direction only: the laptop announced on a timer and the phone sat in a
/// blocking receive until one arrived. That is fine when the timer is short, and the timer *is* short —
/// 5 s while nothing is connected — but it puts the whole reconnect latency on a schedule the phone cannot
/// influence, and a phone whose socket was bound before a network change may not receive on the new
/// interface at all. It is then deaf until its own timeout expires, however often we shout.
///
/// A reply costs one datagram and makes the phone's own broadcast a *question* rather than an
/// announcement, so the answer arrives in a round trip instead of on the next tick.
///
/// This is **not** auto-connecting, and the distinction is the whole security argument: we answer where we
/// are, we do not initiate a handshake. An unpaired device on a hostile network still cannot pull this
/// machine into anything by shouting — it learns an address it could already have learned from the
/// periodic broadcast a few seconds later.
pub async fn announce_to(identity: &Identity, to: SocketAddr) -> std::io::Result<()> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    // Slim, for the same reasons the broadcast is slim — and additionally because this one is sent to
    // whoever asked, which is not necessarily anyone we trust yet.
    let line = Packet::Identity(slim(identity))
        .to_line()
        .map_err(std::io::Error::other)?;
    sock.send_to(line.as_bytes(), to).await?;
    Ok(())
}

/// How often we will answer the same address, so replying cannot be turned into an attack.
///
/// A service that answers unsolicited datagrams is a reflector: an attacker spoofs a victim's source
/// address, we send the victim our reply. Two things keep that uninteresting here — the reply is roughly
/// the size of the packet that triggered it, so there is no amplification to gain, and this limiter caps
/// any single address to one reply per second no matter how fast it asks.
///
/// Deliberately keyed on the address and not the device id: the device id comes out of the very packet
/// being rate-limited, so a flooder could vary it freely and defeat the whole thing.
pub struct SolicitLimiter {
    seen: std::sync::Mutex<std::collections::HashMap<IpAddr, std::time::Instant>>,
    every: std::time::Duration,
}

impl SolicitLimiter {
    pub fn new(every: std::time::Duration) -> Self {
        Self { seen: std::sync::Mutex::new(std::collections::HashMap::new()), every }
    }

    /// True when this address may be answered now, recording the decision.
    pub fn allow(&self, who: IpAddr) -> bool {
        self.allow_at(who, std::time::Instant::now())
    }

    /// The clock is a parameter so the policy can be tested without sleeping through it.
    pub fn allow_at(&self, who: IpAddr, now: std::time::Instant) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            // A poisoned lock means some other thread panicked holding it. Refusing to answer is the
            // safe direction: the periodic broadcast still reaches the peer a few seconds later.
            return false;
        };
        // Bounded, so a flooder walking a /8 of spoofed sources cannot grow this map without limit. The
        // cap is far above any real LAN, and clearing wholesale is correct because every entry is by then
        // older than the window would care about in any plausible sequence of real peers.
        if seen.len() > 4096 {
            seen.clear();
        }
        match seen.get(&who) {
            Some(last) if now.duration_since(*last) < self.every => false,
            _ => {
                seen.insert(who, now);
                true
            }
        }
    }
}

/// The parts of an identity a peer needs in order to *connect*.
///
/// Deliberately drops `capabilities` and `plugins`. A peer decides whether to connect based on
/// who we are, not on what we can do — and it learns the rest over TLS a moment later.
fn slim(id: &Identity) -> Identity {
    Identity {
        device_id: id.device_id.clone(),
        device_name: id.device_name.clone(),
        device_type: id.device_type,
        protocol_version: id.protocol_version,
        tcp_port: id.tcp_port,
        capabilities: serde_json::Value::Null,
        plugins: Vec::new(),
        addresses: id.addresses.clone(),
    }
}

/// Listen for peers announcing themselves. Returns each peer's identity and address.
///
/// Note we do **not** rate-limit inbound announcements the way KDE Connect does
/// (it drops a second packet from the same IP "received too quickly", which cost a
/// confusing debugging round). We simply dedupe by device id in the caller.
pub async fn listen_udp(
    our_device_id: String,
    on_identity: impl Fn(Identity, SocketAddr) + Send + 'static,
) -> std::io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", PORT)).await?;
    sock.set_broadcast(true)?;
    info!(port = PORT, "UDP discovery listening");
    let mut buf = vec![0u8; 65535];
    // Counted so a genuinely broken socket still gives up rather than spinning for ever.
    let mut consecutive_errors = 0u32;
    loop {
        let (n, addr) = match sock.recv_from(&mut buf).await {
            Ok(v) => {
                consecutive_errors = 0;
                v
            }
            Err(e) => {
                // Returning here ended discovery for the lifetime of the daemon. A UDP receive fails
                // transiently for reasons that have nothing to do with this socket — an ICMP
                // port-unreachable from an earlier send arriving as ECONNREFUSED is the common one, and a
                // route changing gives ENETUNREACH — and after that the phone could broadcast for ever
                // without being heard, with nothing in the log to say why.
                consecutive_errors += 1;
                if consecutive_errors >= 50 {
                    tracing::error!("UDP discovery failed {consecutive_errors} times running: {e}");
                    return Err(e);
                }
                tracing::warn!("UDP discovery receive failed ({e}); continuing to listen");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let Ok(text) = std::str::from_utf8(&buf[..n]) else { continue };
        match Packet::from_line(text) {
            Ok(Packet::Identity(id)) => {
                // Our own broadcast comes straight back to us on every interface.
                // Without this the daemon "discovers" itself, which polluted the peer
                // list and — worse — made the link probe retarget onto our own
                // addresses and report a 0.11 ms self-ping as the link to the phone.
                if id.device_id == our_device_id {
                    continue;
                }
                if id.protocol_version != PROTOCOL_VERSION {
                    warn!(
                        peer = %id.device_name,
                        theirs = id.protocol_version,
                        ours = PROTOCOL_VERSION,
                        "refusing peer: protocol version mismatch"
                    );
                    continue;
                }
                on_identity(id, addr);
            }
            Ok(other) => debug!(?other, "non-identity packet on discovery port"),
            Err(e) => debug!("undecodable discovery packet from {addr}: {e}"),
        }
    }
}

/// A peer opening the bulk plane. See `protocol::bulk`.
///
/// Given the negotiated request and the live TLS stream, already past the JSON handshake and
/// ready for binary framing. The handler owns the stream for its lifetime.
pub type BulkHandler = Arc<
    dyn Fn(BulkRequest, BulkStream) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// The concrete server-side stream type, so the handler does not have to be generic.
pub type BulkStream = tokio_rustls::server::TlsStream<TcpStream>;

#[derive(Debug, Clone)]
pub struct BulkRequest {
    pub device_id: String,
    pub kind: super::bulk::StreamKind,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// See `Packet::BulkOpen::target`.
    pub target: String,
    /// See `Packet::BulkOpen::rotation`.
    pub rotation: u32,
    /// See `Packet::BulkOpen::sample_rate`. Zero means "use the default".
    pub sample_rate: u32,
    /// See `Packet::BulkOpen::channels`. Zero means "use the default".
    pub channels: u32,
    pub fingerprint: String,
    pub addr: SocketAddr,
}

/// Accept TLS connections. We are the TLS **server** here because a peer connects
/// back to us after seeing our announcement.
pub async fn serve_tls(
    id: Arc<tls::Identity>,
    our_identity: Arc<Identity>,
    sessions: Arc<super::session::Sessions>,
    dispatch: super::session::Dispatch,
    on_peer: Arc<dyn Fn(Identity, String, SocketAddr) + Send + Sync>,
    on_bulk: BulkHandler,
) -> anyhow::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", PORT)).await?;
    info!(port = PORT, fingerprint = %id.fingerprint, "TLS listener ready");

    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                warn!("accept failed: {e}");
                continue;
            }
        };
        let id = id.clone();
        let on_peer = on_peer.clone();
        let ours = our_identity.clone();
        let ss = sessions.clone();
        let dp = dispatch.clone();
        let ob = on_bulk.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_incoming(stream, addr, id, ours, ss, dp, on_peer, ob).await {
                // `info`, not `debug`. "My phone will not connect" is answered by this line, and at
                // debug it is invisible in the default configuration — which is precisely how a
                // gst pipeline failure once hid for a day behind a log level. A rejected or
                // abandoned connection is rare on a home LAN, so the noise is affordable and the
                // silence was not.
                info!("connection from {addr} did not become a session: {e}");
            }
        });
    }
}

async fn handle_incoming(
    stream: TcpStream,
    addr: SocketAddr,
    id: Arc<tls::Identity>,
    our_identity: Arc<Identity>,
    sessions: Arc<super::session::Sessions>,
    dispatch: super::session::Dispatch,
    on_peer: Arc<dyn Fn(Identity, String, SocketAddr) + Send + Sync>,
    on_bulk: BulkHandler,
) -> anyhow::Result<()> {
    stream.set_nodelay(true)?; // virtual input is jitter-bound (§2.3); never Nagle it
    let (verifier, seen) = tls::TofuVerifier::new();
    let cfg = tls::server_config(&id, verifier)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(cfg);

    // Bounded, because an unfinished handshake is indistinguishable from a working one to everything
    // except the clock. A peer that completes the TCP connection and then says nothing holds this task
    // for ever: observed live as two established sockets to one phone where only one had become a
    // session, the other stuck here since the phone abandoned it without closing. It is also the
    // cheapest possible way for anything on the LAN to accumulate tasks in this daemon.
    let tls_stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "TLS handshake from {addr} did not finish within {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            )
        })??;
    let peer_fp = seen
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| "<unknown>".into());
    info!(%addr, fingerprint = %peer_fp, "TLS established");

    // BOTH sides send their identity immediately after the handshake, then both read.
    //
    // This symmetry is not cosmetic. The first version only *read* here and then
    // dropped the socket, so the phone — which writes its identity and then waits for
    // ours — got an EOF mid-read and reported
    // "Read error: ssl=...: I/O error during system call". Caught by end-to-end
    // testing against the real app; a loopback self-test could not have found it,
    // because both ends of that were the same asymmetric implementation.
    let mut reader = BufReader::new(tls_stream);
    {
        let line = Packet::Identity((*our_identity).clone()).to_line()?;
        reader.get_mut().write_all(line.as_bytes()).await?;
        reader.get_mut().flush().await?;
    }

    let mut line = String::new();
    // Same reasoning as the handshake above: a peer that completes TLS and then never sends its
    // identity is not a peer. Cancelling `read_line` here is safe because the connection is abandoned
    // outright on timeout — nothing later reads the buffer.
    let n = tokio::time::timeout(HANDSHAKE_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "{addr} completed TLS but sent no identity within {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            )
        })??;
    if n == 0 {
        anyhow::bail!("peer closed before sending identity");
    }
    match Packet::from_line(&line)? {
        Packet::Identity(peer) => {
            info!(
                device = %peer.device_name,
                id = %peer.device_id,
                plugins = peer.plugins.len(),
                "peer identified"
            );
            on_peer(peer.clone(), peer_fp.clone(), addr);
            // Hand the live stream to the session loop. It stays open until the peer
            // goes away — which on Android is routine, not an error (§3.4).
            let stream = reader.into_inner();
            super::session::run(
                stream, peer, peer_fp, sessions, dispatch, &our_identity.device_id,
            )
            .await
        }
        Packet::BulkOpen {
            device_id, stream: kind, width, height, fps, target, rotation, sample_rate, channels,
        } => {
            info!(
                %addr, device = %device_id, stream = kind.label(),
                width, height, fps, rotation, sample_rate, channels, "bulk plane opened"
            );
            // A kind this build does not know is refused *here*, with a reason, rather than being
            // handed to a manager that would have to invent a behaviour for it. The refusal is a
            // real `bulk_accept` line, so a newer phone learns what this laptop actually serves
            // instead of watching the socket close mid-handshake and reporting "no accept
            // received" — see the note on `StreamKind`'s hand-written `Deserialize`.
            if kind == super::bulk::StreamKind::Unknown {
                let reason = format!(
                    "this laptop does not know that stream kind. It serves: {}. Update the daemon, \
                     or ask for one of those.",
                    super::bulk::StreamKind::SERVED.join(", ")
                );
                let nack = Packet::BulkAccept { ok: false, reason }.to_line()?;
                reader.get_mut().write_all(nack.as_bytes()).await?;
                reader.get_mut().flush().await?;
                return Ok(());
            }
            // Accept, then hand over. The acknowledgement goes out *before* the switch to
            // binary framing so the peer knows when to stop expecting JSON — without it the
            // opener cannot tell a slow accept from a rejection it will never receive.
            let ack = Packet::BulkAccept { ok: true, reason: String::new() }.to_line()?;
            reader.get_mut().write_all(ack.as_bytes()).await?;
            reader.get_mut().flush().await?;

            // `into_inner` discards BufReader's buffer. Safe here and only here: the ack was
            // just written and the peer sends nothing between its BulkOpen line and its first
            // binary frame, so there is nothing buffered to lose. Doing this after any
            // further reads would silently eat the start of the video.
            let raw = reader.into_inner();
            let req = BulkRequest {
                device_id,
                kind,
                width,
                height,
                fps,
                target,
                rotation,
                sample_rate,
                channels,
                fingerprint: peer_fp,
                addr,
            };
            on_bulk(req, raw).await;
            Ok(())
        }
        other => anyhow::bail!("expected identity or bulk-open first, got {other:?}"),
    }
}

/// Connect to a peer that announced itself, and send our identity.
/// We are the TLS **client** in this direction.
pub async fn connect_to_peer(
    addr: SocketAddr,
    id: Arc<tls::Identity>,
    our_identity: Identity,
) -> anyhow::Result<String> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    let (verifier, seen) = tls::TofuVerifier::new();
    let cfg = tls::client_config(&id, verifier)?;
    let connector = tokio_rustls::TlsConnector::from(cfg);
    // The peer's certificate is pinned by fingerprint, not by name, so the SNI value
    // is irrelevant — but rustls requires a syntactically valid one.
    let sni = rustls::pki_types::ServerName::try_from("orbit.local")?;
    let mut tls_stream = connector.connect(sni, stream).await?;

    let line = Packet::Identity(our_identity).to_line()?;
    tls_stream.write_all(line.as_bytes()).await?;
    tls_stream.flush().await?;

    // The server sends its identity too. Read it so both sides end up informed and
    // neither is left waiting.
    {
        let mut reader = BufReader::new(&mut tls_stream);
        let mut peer_line = String::new();
        match reader.read_line(&mut peer_line).await {
            Ok(n) if n > 0 => match Packet::from_line(&peer_line) {
                Ok(Packet::Identity(peer)) => {
                    info!(device = %peer.device_name, "peer identity received");
                }
                Ok(other) => debug!(?other, "unexpected first packet from server"),
                Err(e) => debug!("undecodable identity from server: {e}"),
            },
            Ok(_) => debug!("server closed without sending identity"),
            Err(e) => debug!("no identity from server: {e}"),
        }
    }

    let fp = seen
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| "<unknown>".into());
    // One-shot: this path exists for the pairing screen, which only needs to see a
    // fingerprint. It deliberately hangs up, which produces an immediate
    // "session open"/"session closed" pair in the log — expected, not a fault.
    info!(%addr, fingerprint = %fp, "one-shot handshake complete (closing)");
    Ok(fp)
}

#[cfg(test)]
mod address_order_tests {
    use super::*;
    use crate::transport::probe::classify;
    use crate::transport::TransportKind;

    /// Interface names taken from the real machine, including the USB tether whose name changes
    /// between sessions (`enp0s20f0u1` one day, `enp0s20f0u2` the next).
    #[test]
    fn usb_tethering_is_offered_before_wifi() {
        let found = vec![
            (classify("wlp1s0"), "192.168.0.62".to_string()),
            (classify("enp0s20f0u1"), "192.168.15.36".to_string()),
        ];
        assert_eq!(
            order_by_preference(found),
            vec!["192.168.15.36".to_string(), "192.168.0.62".to_string()],
            "the tether measured 0.73ms against Wi-Fi's 3.25ms, so it must be tried first"
        );
    }

    #[test]
    fn wired_beats_wifi_but_loses_to_tethering() {
        let found = vec![
            (classify("wlp1s0"), "10.0.0.2".to_string()),
            (classify("enp0s31f6"), "10.0.1.2".to_string()),
            (classify("usb0"), "10.0.2.2".to_string()),
        ];
        assert_eq!(
            order_by_preference(found),
            vec!["10.0.2.2".to_string(), "10.0.1.2".to_string(), "10.0.0.2".to_string()]
        );
    }

    #[test]
    fn equal_kinds_keep_their_original_order() {
        // Stability matters: a peer that remembered the first address should keep finding it first.
        let found = vec![
            (TransportKind::Wifi, "a".to_string()),
            (TransportKind::Wifi, "b".to_string()),
            (TransportKind::Wifi, "c".to_string()),
        ];
        assert_eq!(order_by_preference(found), vec!["a", "b", "c"]);
    }

    #[test]
    fn the_real_interface_names_classify_as_expected() {
        // Guards the classifier itself: if `enp0s20f0u1` ever stopped reading as USB, the ordering
        // above would silently invert and nothing else would notice.
        assert_eq!(classify("enp0s20f0u1"), TransportKind::UsbTethering);
        assert_eq!(classify("enp0s20f0u2"), TransportKind::UsbTethering);
        assert_eq!(classify("wlp1s0"), TransportKind::Wifi);
        assert_eq!(classify("enp0s31f6"), TransportKind::Ethernet);
    }
}

#[cfg(test)]
mod solicit_tests {
    use super::SolicitLimiter;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, last))
    }

    #[test]
    fn the_first_ask_from_an_address_is_always_answered() {
        // The whole point is latency for a phone that just changed network, so its first packet must never
        // be the one that gets dropped.
        let l = SolicitLimiter::new(Duration::from_secs(1));
        assert!(l.allow(ip(100)));
    }

    #[test]
    fn a_flood_from_one_address_is_answered_once_per_window() {
        let l = SolicitLimiter::new(Duration::from_secs(1));
        let t0 = Instant::now();
        assert!(l.allow_at(ip(100), t0));
        for ms in [1, 10, 300, 999] {
            assert!(
                !l.allow_at(ip(100), t0 + Duration::from_millis(ms)),
                "answered again after {ms}ms, inside the window"
            );
        }
        assert!(l.allow_at(ip(100), t0 + Duration::from_millis(1_001)));
    }

    #[test]
    fn one_noisy_address_cannot_silence_another() {
        // Keyed per address, so a flooder does not deny the real phone its answer.
        let l = SolicitLimiter::new(Duration::from_secs(1));
        let t0 = Instant::now();
        assert!(l.allow_at(ip(7), t0));
        assert!(!l.allow_at(ip(7), t0));
        assert!(l.allow_at(ip(100), t0), "a different address must still be answered");
    }

    #[test]
    fn the_table_cannot_grow_without_bound() {
        // A flooder walking spoofed sources would otherwise grow this map for as long as the daemon runs.
        let l = SolicitLimiter::new(Duration::from_secs(60));
        let t0 = Instant::now();
        for i in 0..5_000u32 {
            let o = i.to_be_bytes();
            l.allow_at(IpAddr::V4(Ipv4Addr::new(10, o[1], o[2], o[3])), t0);
        }
        assert!(
            l.seen.lock().unwrap().len() <= 4096,
            "table grew past its cap: {}",
            l.seen.lock().unwrap().len()
        );
    }
}

#[cfg(test)]
mod recent_addr_tests {
    use super::recent_addrs;
    use std::net::{IpAddr, Ipv4Addr};

    fn ip(a: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, a, d))
    }

    #[test]
    fn the_newest_addresses_win_because_they_are_the_current_subnet() {
        // The list is appended to as peers are seen, so the tail is the present and the head is history.
        let seen = vec![ip(15, 77), ip(1, 100), ip(43, 5)];
        assert_eq!(recent_addrs(&seen, 2), vec![ip(43, 5), ip(1, 100)]);
    }

    #[test]
    fn duplicates_do_not_consume_the_budget() {
        // A phone reconnecting on one network appends the same address repeatedly; without dedup the
        // whole budget would go to one address and the other subnets would never be tried.
        let seen = vec![ip(1, 100), ip(1, 100), ip(1, 100), ip(15, 77)];
        assert_eq!(recent_addrs(&seen, 3), vec![ip(15, 77), ip(1, 100)]);
    }

    #[test]
    fn the_result_is_capped_however_long_the_history() {
        let seen: Vec<IpAddr> = (1..=60u8).map(|d| ip(1, d)).collect();
        assert_eq!(recent_addrs(&seen, 8).len(), 8);
    }

    #[test]
    fn no_history_means_nothing_to_unicast_to() {
        assert!(recent_addrs(&[], 8).is_empty());
    }
}

#[cfg(test)]
mod local_subnet_tests {
    use super::on_a_local_subnet;
    use std::net::{IpAddr, Ipv4Addr};

    fn v4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(a, b, c, d))
    }

    /// This laptop as measured: ethernet plus a USB tether.
    fn nets() -> Vec<(Ipv4Addr, u8)> {
        vec![(Ipv4Addr::new(192, 168, 1, 0), 24), (Ipv4Addr::new(192, 168, 15, 0), 24)]
    }

    #[test]
    fn the_phones_wifi_and_tether_addresses_are_reachable() {
        assert!(on_a_local_subnet(v4(192, 168, 1, 100), &nets()));
        assert!(on_a_local_subnet(v4(192, 168, 15, 77), &nets()));
    }

    #[test]
    fn the_phones_mobile_address_is_not() {
        // The case that motivated this: a carrier-NAT address the packet capture showed us sending our
        // identity to, out through the default gateway.
        assert!(!on_a_local_subnet(v4(100, 89, 81, 220), &nets()));
    }

    #[test]
    fn a_private_address_on_another_subnet_is_still_not_reachable() {
        // Being private is not the test. A stale 192.168.43.x from an old hotspot is as unreachable as a
        // public address while we are not on that network.
        assert!(!on_a_local_subnet(v4(192, 168, 43, 5), &nets()));
        assert!(!on_a_local_subnet(v4(10, 0, 0, 5), &nets()));
    }

    #[test]
    fn a_wider_prefix_admits_the_whole_range() {
        let wide = vec![(Ipv4Addr::new(192, 168, 0, 0), 16)];
        assert!(on_a_local_subnet(v4(192, 168, 43, 5), &wide));
        assert!(!on_a_local_subnet(v4(192, 169, 0, 1), &wide));
    }

    #[test]
    fn no_local_networks_means_nothing_is_reachable() {
        // Rather than defaulting to "send anyway", which is how the mobile address got a packet.
        assert!(!on_a_local_subnet(v4(192, 168, 1, 100), &[]));
    }
}

#[cfg(test)]
mod usb_order_tests {
    use super::order_by_preference;
    use crate::transport::TransportKind::*;

    /// The cable must be advertised ahead of Wi-Fi, or the peer never reaches it: the phone tries the
    /// broadcast's source address first (proven to carry traffic) and then the advertised list in order,
    /// so anything ranked below Wi-Fi is only tried once Wi-Fi has already failed.
    #[test]
    fn the_usb_cable_outranks_wifi_when_advertised() {
        let ordered = order_by_preference(vec![
            (Wifi, "192.168.1.101".into()),
            (UsbCable, "127.0.0.1".into()),
            (Ethernet, "10.0.0.5".into()),
        ]);
        assert_eq!(ordered.first().map(String::as_str), Some("127.0.0.1"));
    }

    /// Real USB tethering still beats an `adb reverse` tunnel — same cable, but a kernel network device
    /// rather than a hop through `adbd`.
    #[test]
    fn real_tethering_still_outranks_the_adb_tunnel() {
        let ordered = order_by_preference(vec![
            (UsbCable, "127.0.0.1".into()),
            (UsbTethering, "192.168.42.129".into()),
        ]);
        assert_eq!(ordered.first().map(String::as_str), Some("192.168.42.129"));
    }
}
