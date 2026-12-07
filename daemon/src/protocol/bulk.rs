//! The bulk plane — PROJECT_PLAN §2.2's two-plane split, made real.
//!
//! ## Why a second plane rather than reusing the control session
//!
//! File transfer rides the control session as base64 inside newline-JSON, and that is a
//! defensible trade for documents: 33% overhead on a 2 MB photo is 660 KB, paid once.
//! Measured on the real device, a 4 MB round trip cost 5,342,266 bytes on the wire — 33.6%,
//! exactly as predicted.
//!
//! The same arithmetic applied to video is indefensible. A 6 Mbps H.264 stream would become
//! 8 Mbps of base64, on a link that measures ~13 Mbps at home — a third of the budget spent
//! on encoding bytes as text, plus a JSON parse per frame on the phone. So video gets its own
//! connection with binary framing.
//!
//! ## What this plane is, exactly
//!
//! * **The same TLS, the same port, the same pinned certificate.** A bulk connection is
//!   opened the same way as a control one and is authenticated identically. Nothing here
//!   weakens the security model, and no second port has to be reasoned about or firewalled.
//! * **The plane is chosen by the first line.** After the handshake a peer sends either
//!   `Packet::Identity` (control) or `Packet::BulkOpen` (bulk). One line of JSON, then the
//!   connection switches to binary for its lifetime. Reusing the existing newline-JSON for
//!   the negotiation means the discovery, pinning and version checks are unchanged.
//! * **Framing is a 4-byte big-endian length followed by that many bytes.** One frame is one
//!   H.264 access unit. Length-prefixing rather than start-code scanning because the receiver
//!   then never has to buffer-and-search, and a corrupt stream fails at a known boundary
//!   instead of silently resynchronising onto the wrong frame.
//!
//! ## Audio rides the same plane, uncompressed
//!
//! `audio-in` carries the phone's playback audio as **raw little-endian 16-bit PCM, 48 kHz,
//! stereo** — one frame per 20 ms buffer, 3840 bytes plus the 4-byte header. That is 1.536 Mbps,
//! and it is affordable on exactly the measurement in `transport`: USB tethering runs at 158 Mbps
//! with 0.73 ms RTT, so the wire cost is 1% of the link. Even the 2.4 GHz Wi-Fi figure of 13 Mbps
//! leaves room, though it shares that budget with mirroring.
//!
//! Uncompressed is the *point*, not a shortcut. Every codec that would save those bits — Opus, AAC,
//! SBC — buys the saving with algorithmic delay: Opus at its lowest useful framing still adds
//! several milliseconds each way plus a lookahead, and AAC's frame is 1024 samples, 21 ms, before
//! any encoder buffering. This feature is a headset hearing a phone through a laptop, and the delay
//! budget is the whole reason a person would notice it working badly. PCM has no codec delay to
//! spend, needs no decoder on this end, and makes the received bytes directly inspectable — which
//! is what [`AudioLevel`] relies on to tell a working path from a silent one.
//!
//! ## The other direction, `audio-out`, and why it is not a constant 1.536 Mbps
//!
//! `audio-out` is the same contract with the producer swapped: **this laptop's** output, captured
//! from the monitor of whatever its default sink currently is, played on the phone — the phone as a
//! speaker. Same s16le/48 kHz/stereo, same framing, same [`AudioLevel`], and no codec for the same
//! reason: Opus and AAC would each buy back ~1.4 Mbps of a 158 Mbps measured USB-tether link
//! (`transport`) by spending several milliseconds of algorithmic delay plus a decoder on the phone,
//! and delay is the only thing a person listening actually notices.
//!
//! One thing measured here changes the arithmetic, though, and it is why [`pump_pcm_to_frames`]
//! does not simply forward everything it reads. `parec` on `@DEFAULT_MONITOR@` **does not go quiet
//! when nothing is playing** — it delivers digital silence at full rate: measured 2.94 s of audio
//! in 3.02 s of wall time with every one of 564,480 bytes zero, on an idle desktop. Forwarding that
//! would spend 1.536 Mbps and the phone's radio on inaudible zeros for as long as the feature is
//! switched on. So a frame that is bit-exactly silent is counted (so `orbitctl streams` still says
//! "the laptop is playing nothing") and then dropped once the silence has lasted
//! [`SILENCE_HOLD`] — after which the keep-alive is the only traffic, and the phone's own
//! `AudioTrack` underruns into exactly the silence it would have been sent.
//!
//! ## Deliberately not here
//!
//! No retransmission, no reordering, no FEC. This is TCP: it already guarantees order and
//! delivery, and the failure mode that actually matters on a congested link is *latency*, not
//! loss. Adding a reliability layer on top of a reliable transport would add delay to fix a
//! problem that cannot occur. When a link is too slow the answer is to drop frames at the
//! encoder, which is why `Sender` has a bounded queue and discards rather than buffering.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Hard cap on one frame. A 720×1600 keyframe is tens of KB; 8 MiB is far beyond anything
/// legitimate and exists so a hostile or desynchronised peer cannot ask us to allocate
/// gigabytes from a 4-byte header.
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

/// Which stream a bulk connection carries.
///
/// Not `derive(Deserialize)` any more, and the reason is forward compatibility. A derived
/// deserializer fails on a label it does not know, and `Packet::from_line` then returns an error
/// from the *handshake* — so the connection is dropped with no `bulk_accept` at all, and the peer
/// reports "no accept received", which names neither the kind nor the version gap. Mapping an
/// unrecognised label to [`StreamKind::Unknown`] instead lets the negotiation complete far enough
/// to refuse it **with a reason**, which is the whole point of `BulkAccept` carrying one (§3.2).
///
/// This does not retroactively fix the daemons already built; a laptop from before `audio-in`
/// existed still drops the connection. It fixes it for every kind added after this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Phone camera H.264 → `/dev/video9`. Phone is the sender.
    Webcam,
    /// Phone screen H.264 → a window here. Phone is the sender.
    MirrorIn,
    /// A laptop screen or virtual monitor → the phone. Laptop is the sender.
    MirrorOut,
    /// Phone playback audio, raw PCM → this machine's default sink. Phone is the sender.
    ///
    /// The point of the feature: one Bluetooth headset paired to the *laptop only*, hearing both
    /// machines. The laptop's mixer does the mixing, so the headset is an ordinary laptop output
    /// device and nothing Bluetooth-specific is involved on either end.
    AudioIn,
    /// This laptop's own output audio, raw PCM → the phone's speaker. Laptop is the sender.
    ///
    /// The mirror image of [`StreamKind::AudioIn`] and the other half of the same idea: the phone
    /// becomes a speaker or a headset for the laptop, without pairing anything. Captured from the
    /// monitor of the current default sink, so it follows a change of output device rather than
    /// being tied to one.
    AudioOut,
    /// A label this build does not know. Only ever produced by deserialisation, so that a newer
    /// peer's stream kind is refused with an explanation instead of killing the handshake.
    Unknown,
}

impl StreamKind {
    pub fn label(&self) -> &'static str {
        match self {
            StreamKind::Webcam => "webcam",
            StreamKind::MirrorIn => "mirror-in",
            StreamKind::MirrorOut => "mirror-out",
            StreamKind::AudioIn => "audio-in",
            StreamKind::AudioOut => "audio-out",
            StreamKind::Unknown => "unknown",
        }
    }

    /// Which end of the pipeline the stream's byte counter actually sits at.
    ///
    /// This is the distinction that let the virtual-camera bug survive for weeks. The counter is
    /// incremented by whichever pump moves the bytes, and for the three kinds where the *phone*
    /// sends, that pump writes to the child's **stdin** — so a climbing count means "the pipeline is
    /// accepting input", which is not the same claim as "the pipeline is producing output". A
    /// `videorate` element sat in the middle holding every frame, `orbitctl streams` showed
    /// 440 KiB/s and `pipeline=running`, and exactly one frame ever reached `/dev/video9`.
    ///
    /// For `mirror-out` and `audio-out` the pump reads the child's stdout and writes to the socket,
    /// so the same counter is genuinely on the far side of the pipeline and a climbing count does
    /// mean media is coming out.
    ///
    /// Reporting which of the two it is costs nothing and means a status page can no longer imply
    /// the stronger claim. See [`OUTPUT_UNVERIFIED`].
    pub fn counts_output(&self) -> bool {
        match self {
            // The pump reads the pipeline's stdout, so the count is past every element.
            StreamKind::MirrorOut | StreamKind::AudioOut => true,
            // The pump writes the pipeline's stdin. Everything after that is unmeasured.
            StreamKind::Webcam | StreamKind::MirrorIn | StreamKind::AudioIn => false,
            StreamKind::Unknown => false,
        }
    }

    /// Every kind this build can actually serve, for the refusal message. Naming them is what
    /// turns "refused" into "refused, and here is what to ask for instead".
    pub const SERVED: &'static [&'static str] =
        &["webcam", "mirror-in", "mirror-out", "audio-in", "audio-out"];

    /// Does the peer that opened the connection send the media, or receive it?
    ///
    /// Worth being explicit about: `mirror-out` is the one where *we* produce, so the peer
    /// opens the connection and then reads. Getting this backwards deadlocks both ends, each
    /// politely waiting for the other's first frame.
    pub fn opener_sends(&self) -> bool {
        match self {
            StreamKind::Webcam | StreamKind::MirrorIn | StreamKind::AudioIn => true,
            StreamKind::MirrorOut | StreamKind::AudioOut => false,
            // Never pumped either way — refused before it gets that far. `true` only so the
            // match is total without a panic path.
            StreamKind::Unknown => true,
        }
    }

    /// Is this audio rather than video? Audio does not have a geometry and its failure mode is
    /// different (see [`AudioLevel`]), so several places have to branch on it.
    pub fn is_audio(&self) -> bool {
        matches!(self, StreamKind::AudioIn | StreamKind::AudioOut)
    }

    /// The audio stream that must not run at the same time as this one, if any.
    ///
    /// There is exactly one pair and it is a real feedback loop, not a theoretical one. `audio-in`
    /// plays the phone's audio into this laptop's default sink; `audio-out` captures the monitor of
    /// that same sink and sends it back to the phone; Android's playback capture is allowed to
    /// record our own app, so what the phone plays is captured again. Each lap adds the whole
    /// round-trip delay and no lap attenuates, so it climbs to full scale.
    ///
    /// Refusing the second one is the fix rather than filtering, because there is no filter that
    /// makes a loop with unity gain and a variable delay safe — an echo canceller needs a reference
    /// signal and a bounded delay, and this has neither.
    pub fn opposite_audio(&self) -> Option<StreamKind> {
        match self {
            StreamKind::AudioIn => Some(StreamKind::AudioOut),
            StreamKind::AudioOut => Some(StreamKind::AudioIn),
            _ => None,
        }
    }
}

impl serde::Serialize for StreamKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.label())
    }
}

impl<'de> serde::Deserialize<'de> for StreamKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str> as serde::Deserialize>::deserialize(d)?;
        Ok(match s.as_ref() {
            "webcam" => StreamKind::Webcam,
            "mirror-in" => StreamKind::MirrorIn,
            "mirror-out" => StreamKind::MirrorOut,
            "audio-in" => StreamKind::AudioIn,
            "audio-out" => StreamKind::AudioOut,
            other => {
                // Logged here because this is the only place the peer's actual word survives:
                // `Unknown` carries no payload, so the refusal message downstream can list what we
                // serve but cannot echo what was asked for.
                tracing::warn!(
                    requested = %other,
                    served = ?StreamKind::SERVED,
                    "a peer asked to open a bulk stream kind this build does not know"
                );
                StreamKind::Unknown
            }
        })
    }
}

/// Write one frame. Returns false once the peer is gone, never an error to propagate —
/// a stream ending is normal (§3.4).
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, payload: &[u8]) -> bool {
    if payload.len() > MAX_FRAME {
        tracing::warn!(bytes = payload.len(), "refusing to send an oversized frame");
        return false;
    }
    let len = (payload.len() as u32).to_be_bytes();
    if w.write_all(&len).await.is_err() {
        return false;
    }
    if w.write_all(payload).await.is_err() {
        return false;
    }
    // Flushed per frame on purpose. Buffering a video frame to pair it with the next one
    // adds a whole frame interval of latency to save one syscall.
    w.flush().await.is_ok()
}

/// Read one frame into `buf`, returning its length, or `None` at end of stream.
pub async fn read_frame<R: AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
) -> anyhow::Result<Option<usize>> {
    let mut header = [0u8; 4];
    match r.read_exact(&mut header).await {
        Ok(_) => {}
        // A clean EOF at a frame boundary is the peer hanging up, which is expected.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        // Legal and used as a keep-alive: it proves the connection is live without
        // pretending a frame arrived.
        return Ok(Some(0));
    }
    if len > MAX_FRAME {
        anyhow::bail!(
            "peer announced a {len}-byte frame, over the {MAX_FRAME} cap — the stream is \
             desynchronised or the peer is not speaking this protocol"
        );
    }
    buf.resize(len, 0);
    match r.read_exact(buf).await {
        Ok(_) => Ok(Some(len)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            // Mid-frame EOF is different from a clean one and worth saying so: it means the
            // peer died while sending, not that it finished.
            anyhow::bail!("peer closed mid-frame after announcing {len} bytes")
        }
        Err(e) => Err(e.into()),
    }
}

/// Pump `reader` into `writer`, frame by frame, until either end stops.
///
/// Used in both directions: network → pipeline stdin, and pipeline stdout → network. The
/// pipeline side is *not* framed (it is a raw H.264 byte stream), so only one side of each
/// pump is framed — hence the two functions below rather than one generic pump.
pub async fn pump_frames_to_raw<R, W>(
    mut r: R,
    mut w: W,
    label: &str,
    // Updated as data flows, not at the end. A stream that reports 0 bytes while working is
    // indistinguishable from one that is broken, and this counter is the only thing that
    // tells them apart from outside.
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> u64
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = Vec::new();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    loop {
        match read_frame(&mut r, &mut buf).await {
            Ok(None) => break,
            Ok(Some(0)) => continue, // keep-alive
            Ok(Some(n)) => {
                if w.write_all(&buf[..n]).await.is_err() {
                    tracing::debug!(%label, "pipeline stopped reading");
                    break;
                }
                frames += 1;
                bytes += n as u64;
                counter.store(bytes, std::sync::atomic::Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(%label, "bulk read ended: {e}");
                break;
            }
        }
    }
    let _ = w.flush().await;
    tracing::info!(%label, frames, bytes, "bulk stream in ended");
    bytes
}

/// What the received audio actually contains, as opposed to how much of it arrived.
///
/// This exists because audio has a failure mode that video does not, and the byte counter cannot
/// see it. `AudioPlaybackCaptureConfiguration` on the phone hands back a **fully populated buffer
/// of zeros** when nothing it is allowed to capture is playing — an app that opted out of playback
/// capture, or a phone call, which Android excludes from capture entirely. So the wire is busy at
/// the full 1.536 Mbps, the pipeline is running, `orbitctl streams` shows KiB climbing, and the
/// headset is silent. Byte count and silence are indistinguishable without looking at the samples.
///
/// So the pump looks at them. `silent_frames` against `frames` is the diagnostic that separates
/// "the path is broken" from "the path works and the phone is not playing anything you are allowed
/// to hear", and those two need completely different advice.
///
/// Levels are stored as `f32` bits in an `AtomicU32`: the reader is `orbitctl` via D-Bus, which is
/// not synchronised with the pump in any way, and a torn read of two halves of a float would print
/// a level that never existed.
#[derive(Debug, Default)]
pub struct AudioLevel {
    rms: std::sync::atomic::AtomicU32,
    peak: std::sync::atomic::AtomicU32,
    frames: std::sync::atomic::AtomicU64,
    silent_frames: std::sync::atomic::AtomicU64,
}

impl AudioLevel {
    /// A frame is "silent" only when every sample is exactly zero.
    ///
    /// Exactly zero, not "below a threshold". Digital silence is what an opted-out app or an
    /// excluded usage produces, and it is bit-exact; a threshold would also swallow genuinely quiet
    /// music and report the path as broken when it is working.
    const SILENT: f32 = 0.0;

    /// Fold one PCM frame in. `pcm` is little-endian signed 16-bit, interleaved; channel count
    /// does not matter to either figure.
    pub(crate) fn observe(&self, pcm: &[u8]) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut sum_sq = 0f64;
        let mut peak = 0f32;
        let n = pcm.len() / 2;
        for i in 0..n {
            // i16 assembled explicitly rather than via `from_le_bytes` on a chunk, because an odd
            // trailing byte is possible if a sender ever frames mid-sample and silently dropping
            // it is better than panicking on the slice.
            let v = i16::from_le_bytes([pcm[2 * i], pcm[2 * i + 1]]) as f32 / 32768.0;
            sum_sq += (v as f64) * (v as f64);
            peak = peak.max(v.abs());
        }
        let rms = if n == 0 { 0.0 } else { (sum_sq / n as f64).sqrt() as f32 };
        self.rms.store(rms.to_bits(), Relaxed);
        self.peak.store(peak.to_bits(), Relaxed);
        self.frames.fetch_add(1, Relaxed);
        if peak <= Self::SILENT {
            self.silent_frames.fetch_add(1, Relaxed);
        }
    }

    /// RMS of the most recent frame, 0.0–1.0 of full scale.
    pub fn rms(&self) -> f32 {
        f32::from_bits(self.rms.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn silent_frames(&self) -> u64 {
        self.silent_frames.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Pump framed PCM into a player's stdin, measuring what is in it on the way past.
///
/// A near-copy of [`pump_frames_to_raw`] and deliberately not a generic version of it. The
/// difference is [`AudioLevel::observe`], which is a per-frame cost paid on every byte — 960
/// samples every 20 ms — and adding an `Option<&AudioLevel>` to the video pump would put a branch
/// and a vtable in the path of a 6 Mbps H.264 stream to serve a case it never has. Two short
/// functions are cheaper than one shared one here.
pub async fn pump_audio_to_raw<R, W>(
    mut r: R,
    mut w: W,
    label: &str,
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    level: std::sync::Arc<AudioLevel>,
) -> u64
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = Vec::new();
    let mut frames = 0u64;
    let mut bytes = 0u64;
    loop {
        match read_frame(&mut r, &mut buf).await {
            Ok(None) => break,
            Ok(Some(0)) => continue, // keep-alive
            Ok(Some(n)) => {
                level.observe(&buf[..n]);
                if w.write_all(&buf[..n]).await.is_err() {
                    tracing::debug!(%label, "the player stopped reading");
                    break;
                }
                // Flushed per frame. `pw-play` reads from a pipe and a buffered write would hold a
                // 20 ms frame back waiting for the next one, which is latency spent for nothing —
                // and the whole feature is only usable if the delay stays small.
                if w.flush().await.is_err() {
                    break;
                }
                frames += 1;
                bytes += n as u64;
                counter.store(bytes, std::sync::atomic::Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(%label, "bulk read ended: {e}");
                break;
            }
        }
    }
    let _ = w.flush().await;
    tracing::info!(
        %label, frames, bytes,
        silent = level.silent_frames(),
        "audio stream ended"
    );
    bytes
}

/// Pump a raw H.264 byte stream into framed writes.
///
/// Access-unit boundaries are recovered by scanning for Annex-B start codes, because a pipe
/// gives no framing of its own. `h264parse ... alignment=au` guarantees the producer emits
/// whole access units, so a start code at a read boundary is a real boundary — but a single
/// read can still contain several units or half of one, which is why the scan is needed
/// rather than treating each read as a frame.
pub async fn pump_raw_to_frames<R, W>(
    mut r: R,
    w: W,
    label: &str,
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> u64
where
    R: AsyncRead + Unpin,
    // Readable as well as writable, which a one-way stream should not need. See the split below.
    W: AsyncRead + AsyncWrite + Unpin,
{
    let mut acc: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut frames = 0u64;
    let mut bytes = 0u64;

    // Keep-alive on the produce side, and it is not optional.
    //
    // This direction only ever *writes* when the encoder produces something, and an idle desktop produces
    // nothing at all — so when the peer went away the pump sat blocked on a read that never returned,
    // never attempted a write, and never learned the socket was dead. Observed exactly that: the phone had
    // closed the viewer and gone back to its launcher while the laptop still reported
    // `mirror-out … pipeline=running`, byte counter frozen, holding a Mutter screencast session
    // indefinitely.
    //
    // The other direction already had this, sent by the phone. A zero-length frame is a legal keep-alive in
    // this protocol (see `read_frame`), so the peer needs no change to tolerate it.
    const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(3);

    // And a ceiling on how long one write may take, which the keep-alive alone does not give.
    //
    // Two different ways a vanished peer stalls this loop, and only one of them is a write that
    // fails. Both were measured against a phone whose process was killed with its viewer open:
    //
    // * **Idle screen.** The keep-alive's four bytes fit in the send buffer, so `write_all` returns
    //   success every three seconds and this loop learns nothing until TCP finishes retransmitting
    //   and errors the socket — 2m16s, with `pipeline=running`, a frozen byte counter, a live Mutter
    //   screencast session and GNOME's screen-sharing indicator up for all of it. Nothing in this
    //   function can shorten that; bounding the *stream* is what `MirrorOutActivity`'s End button and
    //   the no-session watcher in `main` are for.
    // * **Active screen.** Access units are tens of kilobytes, so the send buffer fills within a few
    //   frames and `write_all` then parks for as long as TCP keeps trying. That one this bounds.
    //
    // Ten seconds cannot fire on a working stream: a link too congested to drain one access unit in
    // ten seconds has already failed at showing anyone a 6 Mbit/s video.
    const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// Write one frame, treating a write that never finishes as a peer that is gone.
    ///
    /// The stream is not touched again after this returns false: a cancelled TLS write leaves the
    /// session mid-record, so the only safe thing to do with it afterwards is drop it.
    async fn send<W: AsyncWrite + Unpin>(w: &mut W, payload: &[u8]) -> bool {
        matches!(tokio::time::timeout(WRITE_TIMEOUT, write_frame(w, payload)).await, Ok(true))
    }

    // Watch the peer's own end of the socket. It is the fastest news that nobody is watching.
    //
    // `mirror-out` is one-way — the phone opens it and only ever reads, see `StreamKind::opener_sends`
    // — so this side never read the socket at all, and that is precisely how a dead peer stayed
    // invisible here for minutes. A keep-alive write into a socket whose peer is gone is *accepted* by
    // the local kernel and only fails once TCP has finished retransmitting: measured at over 150s with
    // the phone's process killed, the whole time reporting `pipeline=running` with a frozen byte
    // counter and holding a live Mutter screencast session, which is the stale stream this file's
    // keep-alive was written to prevent and could not.
    //
    // The peer's end of that same socket reports the failure at once: measured as `Connection reset
    // by peer (os error 104)` in the same second the phone's process died, while the write side went
    // on accepting four-byte keep-alives as though nothing had happened. The RST was always there —
    // nobody was reading the socket to see it. One 64-byte buffer closes the gap.
    let (mut from_peer, mut w) = tokio::io::split(w);
    let mut unexpected = [0u8; 64];

    loop {
        let read = tokio::select! {
            // Biased so that a peer which has gone is noticed even while the encoder is busy, rather
            // than only during a lull.
            biased;
            got = from_peer.read(&mut unexpected) => match got {
                Ok(0) => {
                    tracing::info!(%label, "the peer closed its end; nothing is reading this stream");
                    break;
                }
                Err(e) => {
                    tracing::info!(%label, "the peer's end of the socket failed: {e}");
                    break;
                }
                // Nothing is expected in this direction. Ignored rather than treated as a fault, so
                // that a later protocol version can add a message here without this build tearing
                // down a perfectly good stream over it.
                Ok(n) => {
                    tracing::debug!(%label, bytes = n, "ignoring input on a one-way stream");
                    continue;
                }
            },
            v = tokio::time::timeout(KEEPALIVE, r.read(&mut chunk)) => v,
        };
        let n = match read {
            // Nothing encoded for a while. Prove the socket is still there, and stop if it is not.
            Err(_) => {
                if !send(&mut w, &[]).await {
                    tracing::info!(%label, "peer went away while the screen was idle");
                    break;
                }
                continue;
            }
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                tracing::debug!(%label, "pipeline output ended: {e}");
                break;
            }
        };
        acc.extend_from_slice(&chunk[..n]);

        // Emit every complete access unit: everything up to the next unit boundary.
        while let Some(next) = next_unit_start(&acc) {
            let unit: Vec<u8> = acc.drain(..next).collect();
            if unit.is_empty() {
                continue;
            }
            if !send(&mut w, &unit).await {
                tracing::debug!(%label, "peer stopped reading");
                acc.clear();
                break;
            }
            frames += 1;
            bytes += unit.len() as u64;
            // Published as it flows, matching the other direction.
            //
            // This direction had no counter at all, so `orbitctl streams` reported `0 KiB` for
            // laptop→phone mirroring however well it was working. That cost real debugging time: a
            // genuinely broken phone decoder and a permanently-zero byte count look identical from here,
            // and the zero was believed.
            counter.store(bytes, std::sync::atomic::Ordering::Relaxed);
        }
        // A single access unit larger than the cap cannot be sent, and holding it forever
        // would grow memory without bound.
        if acc.len() > MAX_FRAME {
            tracing::warn!(%label, bytes = acc.len(), "dropping an oversized access unit");
            acc.clear();
        }
    }
    // Flush the tail, which is a complete unit if the producer exited cleanly.
    if !acc.is_empty() {
        send(&mut w, &acc).await;
        frames += 1;
        bytes += acc.len() as u64;
        counter.store(bytes, std::sync::atomic::Ordering::Relaxed);
    }
    tracing::info!(%label, frames, bytes, "bulk stream out ended");
    bytes
}

/// How long this laptop's output must be bit-exactly silent before `audio-out` stops sending it.
///
/// Silence suppression needs a hold because `parec` reports the *sink*, and a sink is momentarily
/// zero more often than a listener is: between tracks, at a fade, across the gap while a player
/// re-opens the device. Cutting at the first zero frame and resuming at the first non-zero one would
/// therefore hand the phone's `AudioTrack` a stop-start every few seconds for no benefit.
///
/// 500 ms is 25 frames at the 20 ms period — long enough to sit through those gaps, short enough
/// that a genuinely idle desktop stops paying 1.536 Mbps within half a second. Resuming is
/// immediate: the very first non-silent frame is sent, so nothing audible is ever clipped.
pub const SILENCE_HOLD: std::time::Duration = std::time::Duration::from_millis(500);

/// Pump raw PCM from a capture process into framed writes — the `audio-out` produce side.
///
/// A near-copy of [`pump_raw_to_frames`] rather than a generic version of it, for the same reason
/// [`pump_audio_to_raw`] is a near-copy of [`pump_frames_to_raw`]: the two differ in every line that
/// matters. There are no access units to recover here (PCM has no framing to find, only an
/// alignment to respect) and there is a level meter and a silence gate in the path, neither of which
/// belongs anywhere near a 6 Mbps H.264 stream.
///
/// Three things it must get right, all of them things that were wrong first somewhere else:
///
/// * **Frames end on a sample boundary.** A read from a pipe stops wherever the writer's buffer
///   ended, which is mid-sample about three times in four. The phone writes each frame straight into
///   `AudioTrack`, whose `write` requires a whole number of audio frames — so a frame carrying
///   1½ stereo samples either gets rejected or swaps the channels for the rest of the stream. The
///   partial tail is therefore held back and prepended to the next read.
/// * **Silence is measured but not sent**, after [`SILENCE_HOLD`]. See the module note: an idle sink
///   monitor delivers zeros at the full rate rather than nothing, measured at 2.94 s of audio in
///   3.02 s of wall time with all 564,480 bytes zero.
/// * **The peer's end of the socket is read, and a lull still writes.** Both for the reasons
///   [`pump_raw_to_frames`] documents at length, and the silence gate makes the second one sharper
///   rather than softer: while suppressing, this side writes *nothing at all* for as long as the
///   laptop stays quiet, which is precisely the state in which a vanished phone used to stay
///   invisible for minutes.
pub async fn pump_pcm_to_frames<R, W>(
    mut r: R,
    w: W,
    label: &str,
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    level: std::sync::Arc<AudioLevel>,
    // Bytes per audio frame: channels x 2, since the wire format is 16-bit.
    sample_bytes: usize,
) -> u64
where
    R: AsyncRead + Unpin,
    // Readable as well as writable: the peer's end is watched. See `pump_raw_to_frames`.
    W: AsyncRead + AsyncWrite + Unpin,
{
    // Same value and same reason as the video produce side, and load-bearing here whenever the
    // laptop is quiet — that is the only traffic on the stream while silence is suppressed.
    const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(3);
    // A vanished peer accepts writes into the local send buffer until TCP gives up retransmitting,
    // measured at over 150 s on the video path. At 192 KB/s the buffer fills in about a second, so
    // this is the bound that actually fires for audio-out. Ten seconds cannot fire on a working
    // stream: a link that cannot drain 20 ms of PCM in ten seconds has already failed.
    const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    async fn send<W: AsyncWrite + Unpin>(w: &mut W, payload: &[u8]) -> bool {
        matches!(tokio::time::timeout(WRITE_TIMEOUT, write_frame(w, payload)).await, Ok(true))
    }

    // Guarded because a zero would make the alignment arithmetic divide by zero, and the caller's
    // channel count comes from the peer's negotiation.
    let sample_bytes = sample_bytes.max(1);
    // 32 KiB is eight 20 ms stereo periods. Large enough that a scheduling hiccup does not lose
    // capture data to a full pipe, small enough that one frame never approaches `MAX_FRAME`.
    let mut chunk = vec![0u8; 32 * 1024];
    // Only ever holds the mid-sample tail of the previous read — at most `sample_bytes - 1` bytes.
    let mut acc: Vec<u8> = Vec::with_capacity(8 * 1024);
    let (mut from_peer, mut w) = tokio::io::split(w);
    let mut unexpected = [0u8; 64];

    let mut frames = 0u64;
    let mut bytes = 0u64;
    let mut suppressed = 0u64;
    // Tokio's clock, not `std`'s, so a paused-time test measures the same thing this does.
    let mut silent_since: Option<tokio::time::Instant> = None;
    let mut last_sent = tokio::time::Instant::now();

    loop {
        let read = tokio::select! {
            // Biased so a phone that has gone is noticed even while capture is delivering flat out,
            // which — unlike a screen — it always is.
            biased;
            got = from_peer.read(&mut unexpected) => match got {
                Ok(0) => {
                    tracing::info!(%label, "the phone closed its end; nothing is listening");
                    break;
                }
                Err(e) => {
                    tracing::info!(%label, "the phone's end of the socket failed: {e}");
                    break;
                }
                // Nothing is expected from the phone on this stream. Ignored rather than fatal, so a
                // later protocol version can add a message here — a volume request, say — without
                // this build tearing down a working stream over it.
                Ok(n) => {
                    tracing::debug!(%label, bytes = n, "ignoring input on a one-way stream");
                    continue;
                }
            },
            v = tokio::time::timeout(KEEPALIVE, r.read(&mut chunk)) => v,
        };
        let n = match read {
            // Capture itself has stalled — not the same as silence, which arrives as zeros. Prove
            // the socket is still there so this is not the state in which a dead phone hides.
            Err(_) => {
                if !send(&mut w, &[]).await {
                    tracing::info!(%label, "the phone went away while capture was stalled");
                    break;
                }
                last_sent = tokio::time::Instant::now();
                continue;
            }
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                tracing::debug!(%label, "capture output ended: {e}");
                break;
            }
        };
        acc.extend_from_slice(&chunk[..n]);
        let whole = acc.len() - acc.len() % sample_bytes;
        if whole == 0 {
            continue;
        }

        // Measured before the gate, always. `orbitctl streams` reporting "every frame was digital
        // silence" is how "the phone is not playing this" is told apart from "the laptop is playing
        // nothing", and a gate that skipped the meter would make the second one look like the first.
        level.observe(&acc[..whole]);
        let quiet_for = if acc[..whole].iter().all(|b| *b == 0) {
            silent_since.get_or_insert_with(tokio::time::Instant::now).elapsed()
        } else {
            silent_since = None;
            std::time::Duration::ZERO
        };

        if quiet_for >= SILENCE_HOLD {
            suppressed += 1;
            acc.drain(..whole);
            if last_sent.elapsed() >= KEEPALIVE {
                if !send(&mut w, &[]).await {
                    tracing::info!(%label, "the phone went away while the laptop was silent");
                    break;
                }
                last_sent = tokio::time::Instant::now();
            }
            continue;
        }

        if !send(&mut w, &acc[..whole]).await {
            tracing::debug!(%label, "the phone stopped reading");
            break;
        }
        last_sent = tokio::time::Instant::now();
        frames += 1;
        bytes += whole as u64;
        counter.store(bytes, std::sync::atomic::Ordering::Relaxed);
        acc.drain(..whole);
    }
    if !acc.is_empty() {
        // Not sendable and not lost data worth a warning: it is under one sample, held back on
        // purpose, and the stream is over.
        tracing::debug!(%label, bytes = acc.len(), "dropping a partial sample at the end");
    }
    tracing::info!(
        %label, frames, bytes, suppressed,
        silent = level.silent_frames(),
        "audio stream out ended"
    );
    bytes
}

/// Index of the next Annex-B start code that begins a *new* unit, given a buffer whose first
/// unit starts at index 0.
///
/// ## The bug this replaced
///
/// The first version took a `from` offset and scanned for any start code at or after it, called
/// as `find_start_code(&acc, 1)`. That is wrong in a way that is easy to miss: a 4-byte start
/// code `00 00 00 01` *contains* a 3-byte one at offset 1. So scanning from 1 matched
/// immediately, drained a single byte, and emitted a 1-byte "frame" — over and over.
///
/// It was invisible end to end, because the receiver runs `h264parse`, which re-frames an
/// Annex-B stream regardless of where it was chopped. The only symptom was the frame *count*:
/// 136 frames for 1166 bytes, about eight bytes each. A unit test caught it; no amount of
/// looking at decoded pictures would have.
///
/// So this function now skips the leading start code explicitly rather than trusting an offset,
/// and reports the index of the leading zero so the caller keeps the start code with its unit —
/// a decoder needs it.
fn next_unit_start(buf: &[u8]) -> Option<usize> {
    // Length of the start code at index 0, if any.
    let lead = if buf.len() >= 4 && buf[0] == 0 && buf[1] == 0 && buf[2] == 0 && buf[3] == 1 {
        4
    } else if buf.len() >= 3 && buf[0] == 0 && buf[1] == 0 && buf[2] == 1 {
        3
    } else {
        0
    };

    let mut i = lead.max(1);
    while i + 3 <= buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if buf[i + 2] == 1 {
                // A 3-byte code here may be the tail of a 4-byte one starting at i-1.
                let start = if i > 0 && buf[i - 1] == 0 { i - 1 } else { i };
                if start >= lead {
                    return Some(start);
                }
            } else if i + 4 <= buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_the_leading_start_code_it_is_standing_on() {
        // This is the regression. A 4-byte lead code contains a 3-byte one at offset 1, and the
        // old scanner matched it, emitting one-byte frames.
        let b = [0, 0, 0, 1, 9, 9, 9, 9, 0, 0, 1, 5];
        assert_eq!(next_unit_start(&b), Some(8));
    }

    #[test]
    fn finds_a_four_byte_code_as_the_next_unit() {
        let b = [0, 0, 0, 1, 9, 9, 0, 0, 0, 1, 7];
        assert_eq!(next_unit_start(&b), Some(6));
    }

    #[test]
    fn handles_a_three_byte_lead() {
        let b = [0, 0, 1, 9, 9, 9, 0, 0, 1, 4];
        assert_eq!(next_unit_start(&b), Some(6));
    }

    #[test]
    fn none_when_there_is_only_one_unit() {
        assert_eq!(next_unit_start(&[0, 0, 0, 1, 9, 9, 9, 9]), None);
    }

    #[test]
    fn no_false_positive_on_short_buffers() {
        assert_eq!(next_unit_start(&[0, 0]), None);
        assert_eq!(next_unit_start(&[0, 0, 0]), None);
        assert_eq!(next_unit_start(&[]), None);
    }

    #[tokio::test]
    async fn frame_round_trip() {
        let payload = vec![7u8; 1000];
        let mut wire = Vec::new();
        assert!(write_frame(&mut wire, &payload).await);
        let mut out = Vec::new();
        let n = read_frame(&mut wire.as_slice(), &mut out).await.unwrap();
        assert_eq!(n, Some(1000));
        assert_eq!(out, payload);
    }

    #[tokio::test]
    async fn oversized_length_is_rejected_not_allocated() {
        // 0xFFFFFFFF would be a 4 GiB allocation if the cap were not checked first.
        let wire = vec![0xFF, 0xFF, 0xFF, 0xFF];
        let mut out = Vec::new();
        assert!(read_frame(&mut wire.as_slice(), &mut out).await.is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn an_unknown_stream_kind_deserialises_instead_of_failing() {
        // The whole reason StreamKind has a hand-written Deserialize. A derived one errors here,
        // which kills the handshake before a reason can be sent.
        let k: StreamKind = serde_json::from_str("\"holo-deck\"").unwrap();
        assert_eq!(k, StreamKind::Unknown);
        // And the ones we do serve still round-trip through their wire labels.
        for kind in [StreamKind::Webcam, StreamKind::MirrorIn, StreamKind::MirrorOut, StreamKind::AudioIn] {
            let wire = serde_json::to_string(&kind).unwrap();
            assert_eq!(wire, format!("\"{}\"", kind.label()));
            assert_eq!(serde_json::from_str::<StreamKind>(&wire).unwrap(), kind);
        }
    }

    #[test]
    fn digital_silence_is_counted_as_silence_and_a_tone_is_not() {
        let level = AudioLevel::default();
        // 480 stereo samples of nothing: exactly what playback capture returns while a call is on
        // the phone, or while the only thing playing has opted out.
        level.observe(&vec![0u8; 1920]);
        assert_eq!(level.silent_frames(), 1);
        assert_eq!(level.rms(), 0.0);

        // A full-scale square wave: RMS is 1.0 by construction, so this pins the scaling rather
        // than just checking it is "more than zero".
        let mut pcm = Vec::new();
        for _ in 0..480 {
            pcm.extend_from_slice(&i16::MIN.to_le_bytes());
            pcm.extend_from_slice(&i16::MIN.to_le_bytes());
        }
        level.observe(&pcm);
        assert_eq!(level.frames(), 2);
        assert_eq!(level.silent_frames(), 1, "the tone must not be counted as silent");
        assert!((level.rms() - 1.0).abs() < 1e-6, "rms was {}", level.rms());
        assert!((level.peak() - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn the_audio_pump_forwards_pcm_and_measures_it() {
        // 100 frames of a 1 kHz sine at half scale. RMS of a sine at amplitude 0.5 is 0.3536, and
        // checking the *value* rather than "non-zero" is what makes this a test of the meter and
        // not just of the plumbing.
        let mut wire = Vec::new();
        let mut expected = Vec::new();
        for f in 0..100u32 {
            let mut frame = Vec::new();
            for i in 0..960u32 {
                let t = (f * 960 + i) as f32 / 48_000.0;
                let v = (0.5 * (2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 32767.0) as i16;
                frame.extend_from_slice(&v.to_le_bytes());
            }
            expected.extend_from_slice(&frame);
            write_frame(&mut wire, &frame).await;
        }
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let level = std::sync::Arc::new(AudioLevel::default());
        let mut played = Vec::new();
        let n = pump_audio_to_raw(
            wire.as_slice(), &mut played, "test", counter.clone(), level.clone(),
        )
        .await;
        assert_eq!(n, expected.len() as u64);
        assert_eq!(played, expected, "the player must receive the samples unchanged");
        assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), n);
        assert_eq!(level.frames(), 100);
        assert_eq!(level.silent_frames(), 0);
        assert!((level.rms() - 0.3536).abs() < 0.01, "rms was {}", level.rms());
    }

    /// 20 ms of 1 kHz sine, half scale, s16le stereo — one `audio-out` frame's worth.
    fn tone(frames: usize, from: usize) -> Vec<u8> {
        let mut pcm = Vec::new();
        for i in 0..(960 * frames) {
            let t = (from * 960 + i) as f32 / 48_000.0;
            let v = (0.5 * (2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 32767.0) as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        pcm
    }

    #[tokio::test]
    async fn the_pcm_pump_keeps_frames_on_a_sample_boundary() {
        // Five bytes at a time, so almost every read ends mid-sample. That is not a contrived
        // input: `parec` writes into a pipe and a read stops wherever its buffer did, and the
        // phone's `AudioTrack.write` needs a whole number of audio frames — a frame carrying 1½
        // stereo samples swaps the channels for the rest of the stream.
        let pcm = tone(8, 0);
        let (mut producer, capture) = tokio::io::duplex(4096);
        let payload = pcm.clone();
        tokio::spawn(async move {
            for piece in payload.chunks(5) {
                if producer.write_all(piece).await.is_err() {
                    return;
                }
            }
            // Dropped here: end of capture, which is how a stopped pipeline looks.
        });

        let (net, mut phone) = tokio::io::duplex(16 * 1024);
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let level = std::sync::Arc::new(AudioLevel::default());
        let c2 = counter.clone();
        let l2 = level.clone();
        let pump = tokio::spawn(async move {
            pump_pcm_to_frames(capture, net, "test", c2, l2, 4).await
        });

        let mut got: Vec<u8> = Vec::new();
        let mut buf = Vec::new();
        while got.len() < pcm.len() {
            match read_frame(&mut phone, &mut buf).await.unwrap() {
                None => break,
                Some(0) => continue,
                Some(n) => {
                    assert_eq!(n % 4, 0, "a {n}-byte frame splits a stereo sample");
                    got.extend_from_slice(&buf[..n]);
                }
            }
        }
        let sent = pump.await.unwrap();
        assert_eq!(got, pcm, "the phone must receive the samples unchanged");
        assert_eq!(sent, pcm.len() as u64);
        assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), sent);
        assert_eq!(level.silent_frames(), 0, "a tone must not be counted as silence");
        assert!((level.rms() - 0.3536).abs() < 0.01, "rms was {}", level.rms());
    }

    #[tokio::test(start_paused = true)]
    async fn silence_is_measured_and_then_stops_being_sent() {
        // The measurement this exists for: `parec` on an idle sink monitor delivers digital silence
        // at the full rate — 2.94 s of zeros in 3.02 s of wall time — so without a gate `audio-out`
        // costs 1.536 Mbps of the phone's radio for as long as it is switched on, playing nothing.
        let (mut producer, capture) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            loop {
                if producer.write_all(&[0u8; 3840]).await.is_err() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });

        let (net, mut phone) = tokio::io::duplex(64 * 1024);
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let level = std::sync::Arc::new(AudioLevel::default());
        let l2 = level.clone();
        let pump = tokio::spawn(async move {
            pump_pcm_to_frames(capture, net, "test", counter, l2, 4).await
        });

        let mut audio = 0usize;
        let mut keep_alives = 0usize;
        let mut buf = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(left, read_frame(&mut phone, &mut buf)).await {
                Err(_) => break,
                Ok(Ok(Some(0))) => keep_alives += 1,
                Ok(Ok(Some(n))) => audio += n,
                Ok(Ok(None)) | Ok(Err(_)) => break,
            }
        }
        // Closing the phone's end is what ends the stream, exactly as a phone walking away does.
        drop(phone);
        let sent = pump.await.unwrap();

        // Sent: the hold, and nothing after it. 500 ms of 20 ms frames is 25 frames of 3840 bytes;
        // one extra is allowed for the frame the hold expires during.
        assert!(
            audio <= 26 * 3840,
            "{audio} bytes of silence were forwarded; the gate should stop at {}",
            26 * 3840
        );
        assert_eq!(audio as u64, sent, "the return value must count only what was sent");
        // Still proving liveness while sending no audio at all — the state in which a phone that
        // has gone would otherwise stay invisible for as long as the laptop stayed quiet.
        assert!(keep_alives >= 1, "no keep-alive arrived during {} s of silence", 5);
        // And still measuring, which is what `orbitctl streams` reads to say the laptop is quiet.
        assert!(
            level.frames() > 200,
            "only {} frames were measured in 5 s of 20 ms capture",
            level.frames()
        );
        assert_eq!(
            level.silent_frames(),
            level.frames(),
            "every frame was zeros, so every frame should count as silent"
        );
    }

    #[tokio::test]
    async fn clean_eof_is_not_an_error() {
        let wire: Vec<u8> = Vec::new();
        let mut out = Vec::new();
        assert_eq!(read_frame(&mut wire.as_slice(), &mut out).await.unwrap(), None);
    }
}

#[cfg(test)]
mod idle_peer_tests {
    use super::*;

    /// The `audio-out` half of the same leak, which the silence gate makes easier to hit.
    ///
    /// A quiet laptop means this pump writes nothing for as long as the quiet lasts, so it is in
    /// exactly the state the video pump was in with a static screen: no write, no error, no way to
    /// learn that the phone is gone. Capture here delivers digital silence at full rate — which is
    /// what an idle sink monitor really does — and the phone's end of the socket is already closed.
    #[tokio::test(start_paused = true)]
    async fn audio_out_returns_when_the_phone_is_gone_and_the_laptop_is_silent() {
        let (mut producer, capture) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            loop {
                if producer.write_all(&[0u8; 3840]).await.is_err() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
        let (dead_phone, gone) = tokio::io::duplex(64);
        drop(gone);

        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let level = std::sync::Arc::new(AudioLevel::default());
        let pumped = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            pump_pcm_to_frames(capture, dead_phone, "test", counter, level, 4),
        )
        .await;

        assert!(
            pumped.is_ok(),
            "the pump never returned: a silent laptop still hides a phone that has gone, which \
             would leave `parec` running and the stream registered for ever"
        );
        assert_eq!(pumped.unwrap(), 0, "nothing audible was captured, so nothing should be sent");
    }

    /// An idle encoder must not stop the pump from noticing that the peer has gone.
    ///
    /// This is the bug the keep-alive exists for, and it is worth a test because nothing about the
    /// symptom points at the cause. A static desktop encodes to nothing, so the pump never wrote,
    /// so it never discovered the closed socket, so `mirror-out` stayed registered with
    /// `pipeline=running` and a frozen byte count while the phone sat on its launcher — holding a
    /// screencast session open indefinitely and blocking the next session from starting.
    ///
    /// The pipeline side here produces nothing at all (a reader that never yields) and the network
    /// side is closed, which is exactly that situation.
    #[tokio::test(start_paused = true)]
    async fn returns_when_the_peer_is_gone_and_nothing_is_being_encoded() {
        // Never yields and never ends: an encoder with a perfectly static screen in front of it.
        let (_keep_alive_tx, silent_pipeline) = tokio::io::duplex(64);

        // A socket whose far end is already gone. Writing to it fails; not writing to it tells you
        // nothing, which was the whole problem.
        let (dead_peer, gone) = tokio::io::duplex(64);
        drop(gone);

        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let pumped = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            pump_raw_to_frames(silent_pipeline, dead_peer, "test", counter),
        )
        .await;

        assert!(
            pumped.is_ok(),
            "the pump never returned: an idle encoder still hides a dead peer, which is the leak \
             this keep-alive was added to close"
        );
        assert_eq!(pumped.unwrap(), 0, "nothing was encoded, so no frames should be reported");
    }
}
