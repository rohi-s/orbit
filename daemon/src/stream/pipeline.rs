//! GStreamer pipeline management — T20, PROJECT_PLAN §1.2a.
//!
//! ## Why `gst-launch-1.0` as a child process, and not the `gstreamer` crate
//!
//! §1.2a already settled the neighbouring question: the `pipewire` crate was dropped because
//! it would not build reproducibly against this machine's PipeWire, and GStreamer was chosen
//! instead. This module makes the second half of that choice explicit — GStreamer is driven
//! as a subprocess rather than linked.
//!
//! * **The pipeline string is the debugging interface.** Every pipeline this module builds
//!   can be copied out of the log and run by hand. That is how all of the numbers below were
//!   obtained, and it is the difference between "mirroring is broken" and "this element
//!   fails to negotiate".
//! * **A crashed pipeline cannot take the daemon with it.** VA-API drivers do fail, and a
//!   segfault in a child costs a restart of that stream rather than the clipboard, the
//!   notifications and the automation API.
//! * **`fdsrc`/`fdsink` are enough.** Everything needed here is "feed bytes in" or "take
//!   bytes out", which stdin/stdout already are. `appsrc`/`appsink` would only be necessary
//!   for per-buffer inspection, which nothing here does.
//!
//! The cost is process overhead per stream and no fine-grained error signalling beyond
//! stderr, both of which are acceptable for at most a handful of concurrent streams.
//!
//! ## Measured on this machine, 18 Aug 2026, GStreamer 1.28.6
//!
//! | Pipeline | Result |
//! |---|---|
//! | encode 720×1600 NV12 → `vah264lpenc` | 300 frames in 4.65 s = **64.5 fps** |
//! | encode 1920×1080 NV12 → `vah264lpenc` | 300 frames in 7.94 s = **37.8 fps** |
//! | decode 720×1600 `vah264dec` | 300 frames in 0.59 s = **508 fps** |
//!
//! All three clear 30 fps with room to spare, which is what makes the phone's link the
//! bottleneck rather than either endpoint (RECON: ~13 Mbps on home Wi-Fi against the 4–8
//! Mbps a watchable 720×1600 stream needs).
//!
//! **The bitrates from that benchmark were deliberately not recorded.** `videotestsrc
//! pattern=ball` is nearly static and compressed to 0.04 Mbps, which is not a fact about
//! anything. Real bitrate has to be measured against real screen content.

use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

/// What a pipeline is for. Used for logging and for the cost report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Phone H.264 → `/dev/video9`, so any app sees a webcam.
    Webcam,
    /// Phone H.264 → a window on this laptop.
    MirrorIn,
    /// A laptop screen or virtual monitor → H.264 → the phone.
    MirrorOut,
    /// Phone playback audio, raw PCM → this machine's default sink.
    AudioIn,
    /// This machine's own output, raw PCM → the phone. The phone as a speaker.
    AudioOut,
    /// A laptop screen → a small raw RGB grid on stdout, for screen-following bias lighting.
    ScreenGrab,
}

impl Role {
    pub fn label(&self) -> &'static str {
        match self {
            Role::Webcam => "webcam",
            Role::MirrorIn => "mirror-in",
            Role::MirrorOut => "mirror-out",
            Role::AudioIn => "audio-in",
            Role::AudioOut => "audio-out",
            Role::ScreenGrab => "screen-grab",
        }
    }
}

/// A pipeline description, kept as data so it can be logged, tested and diffed.
///
/// Held separately from the running process on purpose: the single most useful thing when a
/// stream misbehaves is the exact argument vector, and that must be available even if the
/// child died before it could say anything.
#[derive(Debug, Clone)]
pub struct Spec {
    pub role: Role,
    /// The program to run.
    ///
    /// Almost always `gst-launch-1.0`, and not hardcoded any more because the mirroring window is not a
    /// GStreamer sink: it is a viewer that also has to *capture input*, which `gtkwaylandsink` cannot do.
    /// It still reads H.264 on stdin exactly as `fdsrc` did, so it slots in here unchanged.
    pub program: String,
    pub args: Vec<String>,
    /// True if this pipeline reads its input from stdin.
    pub takes_stdin: bool,
    /// True if this pipeline writes its output to stdout.
    pub gives_stdout: bool,
}

impl Spec {
    /// The command line, exactly as it would be typed. This is the string to paste into a
    /// terminal when something does not work.
    pub fn command_line(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            // Quote only what needs it, so the result stays copy-pasteable.
            //
            // Both branches used to be identical, so nothing was ever quoted and the "paste this to
            // reproduce" line this method exists for was not actually pasteable: the bare `!` separators
            // and the `video/x-raw,...` caps came out unquoted, and a shell would glob or mis-split them.
            // The condition was also wrong — `&&` binds tighter than `||`, so the length test only ever
            // applied to the `!` arm.
            let bare_separator = a == "!";
            let needs_quotes = !bare_separator
                && a.chars().any(|c| " \t'\"\\$&|<>();*?[]#~`".contains(c));
            if needs_quotes {
                s.push('\'');
                // A single quote inside single quotes has to leave and re-enter the quoting.
                s.push_str(&a.replace('\'', "'\\''"));
                s.push('\'');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// H.264 on stdin → `/dev/video9`, for phone-as-webcam (T22).
///
/// Three details that are not optional:
///
/// * **`v4l2loopback` was loaded with `exclusive_caps=1`**, which means the device only
///   advertises a CAPTURE side *while a producer is streaming into it*. A consumer started
///   first sees nothing, and a producer that exits makes the device vanish mid-call. So this
///   pipeline must be started before the app that reads it, and must stay up.
/// * **`sync=false` on the sink.** The frames are already paced by the phone's encoder;
///   letting the sink re-time them against the running clock adds latency and drops frames
///   whenever the network delivers a burst.
/// * **The output format is YUY2, not NV12.** Verified by reading a frame back out: the
///   device reports `YUYV 4:2:2`, and browsers and Zoom expect that from a v4l2 device.
/// * **The sink caps name no framerate.** Not an omission — naming one is what stopped frames
///   reaching the device at all. See [`webcam`].
/// The decode chain for anything the phone sends us: hardware decode, then GPU colour conversion.
///
/// ## The bug this was blamed on, and what it actually was
///
/// Both inbound video paths — webcam and screen mirroring — failed with `not-negotiated (-4)`, which
/// surfaces as `Internal data stream error` from `fdsrc` and reads like a network fault. It is neither a
/// network fault nor, as first concluded, a decoder one.
///
/// The first diagnosis was that VA-API could not decode the stream: `vainfo` on this machine advertises
/// `VAProfileH264Main` and `VAProfileH264High` for decode and no Baseline entry, and the phones encode
/// Constrained Baseline deliberately (no B-frames, so no reordering delay). That was wrong. Constrained
/// Baseline is a CAVLC subset of Main, and this driver decodes it happily through the Main entry —
/// confirmed by letting `decodebin` choose, which picked `vah264dec` and decoded the phone's own captured
/// bytes without complaint.
///
/// The real cause was the *framerate*, downstream, and it is handled in [`webcam`]. Proof, on 5.7 MB of
/// real captured phone video and this exact decoder pair: with `framerate=30/1` in the sink caps it fails,
/// and without it succeeds. Nothing about the decoder had to change.
///
/// `videorate` was the first answer and it was the wrong one — it made the pipeline negotiate and then
/// silently delivered one frame for ever. [`webcam`] carries the measurements and the reason.
///
/// ## Why this is explicit rather than `decodebin`
///
/// `decodebin` looks more robust and is worse here. It negotiates its own output caps, and the buffers
/// that reach `gtkwaylandsink` are then memory the sink cannot map — `Video memory can not be read from
/// userspace`, so mirroring dies at the first frame. Naming the pair keeps VA memory on the GPU from
/// decode through conversion, which is both what the sinks accept and the cheaper path: no download to
/// system memory, no CPU colour conversion.
///
/// The cost is honest: on a machine with no VA-API there is no `vah264dec` and these pipelines will not
/// build. The capability manifest already probes H.264 decode, so that is a detectable condition rather
/// than a silent one.
/// The usual program. Named so the exceptions stand out.
const GST: &str = "gst-launch-1.0";

const DECODE: &[&str] = &["h264parse", "vah264dec", "vapostproc"];

/// The `videoflip` method that turns the phone's frames upright, or `None` when nothing is needed.
///
/// The phone sends the rotation because only it knows both halves: its camera's `SENSOR_ORIENTATION` and
/// how it is being held. Rotating here rather than there is deliberate — the phone is the battery-limited
/// end, and the frames are already being converted on this side anyway.
///
/// `videoflip`'s method names describe the rotation *it applies*, so they map directly.
fn flip_for(rotation: u32) -> Option<&'static str> {
    match rotation % 360 {
        90 => Some("clockwise"),
        180 => Some("rotate-180"),
        270 => Some("counterclockwise"),
        // 0, or any value that is not a right angle. A non-right-angle rotation is not something
        // `videoflip` can express, and guessing the nearest one would silently produce a wrong picture.
        _ => None,
    }
}

pub fn webcam(device: &str, width: u32, height: u32, rotation: u32) -> Spec {
    // A 90 or 270 degree turn exchanges width and height. Naming the *unrotated* size in the caps after
    // the flip cannot negotiate, and that failure looks identical to every other `not-negotiated` — so the
    // swap happens here rather than being discovered later.
    let (out_w, out_h) = match rotation % 360 {
        90 | 270 => (height, width),
        _ => (width, height),
    };

    let mut v: Vec<String> = args(&[
        "-q",
        "fdsrc", "fd=0",
        "!", DECODE[0], "!", DECODE[1], "!", DECODE[2],
    ]);

    if let Some(method) = flip_for(rotation) {
        v.push("!".to_string());
        v.push("videoflip".to_string());
        v.push(format!("method={method}"));
    }

    // **No framerate in these caps, and no `videorate` in front of them.** Both were here, and together
    // they were why the virtual camera never worked.
    //
    // The story is worth keeping because the first fix looked right and made things worse. Android's
    // MediaCodec writes no VUI timing into its SPS, so `h264parse` reports `framerate=0/1` and the decoded
    // buffers carry no usable timeline. Demanding `framerate=30/1` here therefore failed to negotiate —
    // `not-negotiated (-4)`, surfacing as `Internal data stream error` from `fdsrc`, which reads like a
    // network fault and is not one. `videorate` was inserted to absorb that, and it did: the pipeline
    // negotiated, `orbitctl streams` reported `pipeline=running` with a healthy climbing byte count, and
    // the feature was recorded as working.
    //
    // It was not. With nothing to place buffers on a timeline, `videorate` holds each frame waiting for a
    // successor it can rate against and pushes only at EOS — `GST_DEBUG=videorate:6` says "new is best,
    // old never used" once per frame, for ever. Exactly one frame reached /dev/video9 and then nothing.
    // Measured against the live phone on 21 Aug 2026: five reads of the device two seconds apart returned
    // byte-identical frames (md5 ebd434c5...) while the socket delivered ~440 KiB/s, and a consumer asking
    // for two frames blocked until it was killed. That is what reached the user as "the webcam never shows
    // up in my camera app": an app that probes a device by reading a few frames gets one and then hangs.
    //
    // The premise behind `videorate` was simply wrong — `v4l2sink` does not need a framerate at all. Drop
    // the demand and there is nothing to absorb: 150 buffers read out in 5159 ms, 29.1 fps sustained, and
    // consecutive grabs differ. Verified on 7.9 MB of real phone H.264 replayed at the network's 450 KB/s,
    // and then against the phone itself.
    //
    // Leaving the rate unstated is also the honest thing for a webcam. The phone's sensor drops below 30
    // in poor light, and a fixed rate here could only be met by inventing duplicate frames.
    v.extend(args(&[
        "!",
        &format!("video/x-raw,format=YUY2,width={out_w},height={out_h}"),
        "!", "v4l2sink",
        &format!("device={device}"),
        // The frames are already paced by the phone's encoder; letting the sink re-time them against the
        // running clock adds latency and drops frames whenever the network delivers a burst.
        "sync=false",
    ]));

    Spec {
        role: Role::Webcam,
        program: GST.to_string(),
        args: v,
        takes_stdin: true,
        gives_stdout: false,
    }
}

/// Where the interactive viewer lives.
///
/// Looked up next to the repo by default so a development checkout works, and overridable for an
/// installed layout — the same arrangement the voice sidecar uses.
fn viewer_script() -> std::path::PathBuf {
    std::env::var_os("ORBIT_MIRROR_VIEW")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(
                "Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/orbit-mirror-view.py",
            )
        })
}

/// The phone's screen on this laptop, in a window that can also *drive* the phone.
///
/// Not a GStreamer sink. `gtkwaylandsink` displays this perfectly and accepts no input at all, so
/// mirroring was a screenshot that moved: you could watch a message arrive and not reply to it. The viewer
/// reads H.264 on stdin exactly as `fdsrc` did — so nothing about the transport changes — and additionally
/// maps clicks and keystrokes back to the phone.
///
/// Falls back to the plain sink when the viewer is missing, because a window with no input beats no window.
pub fn mirror_in() -> Spec {
    let script = viewer_script();
    if script.exists() {
        return Spec {
            role: Role::MirrorIn,
            program: "python3".to_string(),
            args: vec![script.display().to_string()],
            takes_stdin: true,
            gives_stdout: false,
        };
    }
    tracing::warn!(
        path = %script.display(),
        "the interactive viewer is missing; falling back to a view-only window"
    );
    mirror_in_view_only()
}

/// The original view-only window, kept as the fallback.
pub fn mirror_in_view_only() -> Spec {
    Spec {
        role: Role::MirrorIn,
        program: GST.to_string(),
        args: args(&[
            "-q",
            "fdsrc", "fd=0",
            "!", DECODE[0], "!", DECODE[1], "!", DECODE[2],
            // `gtkwaylandsink`, not `waylandsink`.
            //
            // Two reasons, and the first one cost a debugging session. **`waylandsink` has no
            // `title` property.** Passing one makes gst-launch reject the whole pipeline with
            // `WARNING: erroneous pipeline: no property "title"`, exit immediately, and close its
            // stdin — which the daemon then saw as "the peer sent a frame and the pipeline would
            // not take it". The environment, the decoder and the network were all fine.
            //
            // Second: `waylandsink` renders to a bare surface with no window decoration, so there
            // is nothing to move, resize or close. `gtkwaylandsink` wraps it in a real toplevel,
            // which is what a mirroring window needs to be usable at all.
            "!", "gtkwaylandsink",
            // `sync=false`, because the frames are paced by the phone's encoder and arrive when the
            // network delivers them. Letting the sink re-time them against the pipeline clock adds
            // latency and drops frames on any burst.
            //
            // (The comment here used to say "No `sync=false` here either" directly above the line that
            // passes it — a leftover from when this pipeline did not set it.)
            "sync=false",
        ]),
        takes_stdin: true,
        gives_stdout: false,
    }
}

/// A PipeWire node → H.264 on stdout, for laptop→phone mirroring (T24).
///
/// `node_id` comes from Mutter's `ScreenCast` — either `RecordMonitor` for an existing screen
/// or `RecordVirtual` for a phone-as-second-monitor.
///
/// **Never put `framerate` in the caps.** It must stay variable (`0/1`). A fixed framerate
/// makes the pipeline fail with `not-negotiated (-4)`, which is the single most expensive
/// mistake available here and was already paid for in Phase 0. The size is chosen by the
/// consumer, so `vapostproc` scales rather than the caps demanding.
pub fn mirror_out(
    node_id: u32,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    // True when the source is a `RecordVirtual` monitor.
    //
    // The distinction matters and is not cosmetic. A virtual monitor has **no size of its own**
    // — Mutter creates it at whatever resolution the PipeWire consumer negotiates, so the size
    // has to be requested in the caps immediately after `pipewiresrc`. A physical monitor
    // already has a size, so requesting a different one at the source would fail to negotiate;
    // there the size belongs downstream, where `vapostproc` scales on the GPU.
    is_virtual: bool,
) -> Spec {
    // Output caps differ by target, and forcing both dimensions was wrong for a real screen.
    //
    // `add-borders=true` does NOT letterbox against a caps filter that pins both width and
    // height — `vapostproc` simply scales to fill, so mirroring a landscape desktop into a
    // 720x1600 portrait frame squeezed it into an unreadable column. Verified by decoding a
    // captured frame; nothing in the logs indicated a problem.
    //
    // So for a physical monitor only the **height** is constrained and the width is left for
    // GStreamer to derive from the source's aspect ratio. The result is geometrically correct
    // by construction rather than by arithmetic here, and the phone — which knows its own
    // screen and orientation — does the final fit. Bitrate is the real budget anyway, and that
    // is set on the encoder, so a larger frame costs quality rather than bandwidth.
    //
    // A virtual monitor is different: it is *created* at the size we ask for, so both
    // dimensions are pinned and the aspect matches by definition.
    let out_caps = if is_virtual {
        format!("video/x-raw,format=NV12,width={width},height={height}")
    } else {
        // **No size at all for a physical monitor: it is encoded natively.**
        //
        // Two earlier attempts were worse. Pinning both dimensions to the phone's 720x1600
        // squeezed a landscape desktop into an unreadable column, because `add-borders=true`
        // does not letterbox against a filter that fixes both axes — `vapostproc` just scales
        // to fill. Pinning only the height was worse still: with no pixel-aspect information to
        // work from, GStreamer derived a width of **32**, producing a 32x1080 sliver. Both were
        // invisible in the logs and only showed up by decoding a frame.
        //
        // Encoding natively removes the problem rather than computing around it. The phone knows
        // its own resolution and orientation and can fit the image properly; the daemon does not
        // and would be guessing. Cost is bounded: `vah264lpenc` measured 37.8 fps at 1920x1080,
        // and the bandwidth budget is set by `bitrate` on the encoder, not by frame size — a
        // bigger frame spends the same bits, just spread over more pixels.
        "video/x-raw,format=NV12".to_string()
    };
    // `false` for both targets, and deliberately not a conditional.
    //
    // It was written as an `if is_virtual` with the same value in both arms, which reads as a branch that
    // lost its second case. It is not: the note above records that `add-borders=true` does not letterbox
    // against a caps filter pinning both axes, so the fix was to stop pinning both — after which borders
    // have nothing to do in either case. A constant says that; a conditional invites someone to "restore"
    // the missing behaviour and reintroduce the unreadable-column bug.
    let borders = "add-borders=false";
    let source_caps = if is_virtual {
        // Size but never framerate. See the module note.
        format!("video/x-raw,width={width},height={height}")
    } else {
        "video/x-raw".to_string()
    };
    Spec {
        role: Role::MirrorOut,
        program: GST.to_string(),
        args: args(&[
            "-q",
            "pipewiresrc", &format!("path={node_id}"),
            // do-timestamp so the encoder gets a monotonic clock; without it the first
            // buffers carry no PTS and the encoder emits them out of order.
            "do-timestamp=true",
            "!", &source_caps,
            // add-borders keeps the display aspect ratio by letterboxing instead of
            // stretching. Without it, mirroring a 1920x1080 screen into a 720x1600 portrait
            // frame squeezes the desktop into an unreadable column — verified by decoding a
            // real captured frame, which is the only way that kind of error is visible.
            //
            // Only for the monitor case. A virtual monitor is *created* at the requested size,
            // so its aspect already matches and borders would add nothing but a wasted scale.
            "!", "vapostproc", borders,
            "!", &out_caps,
            "!", "vah264lpenc",
            &format!("bitrate={bitrate_kbps}"),
            // A keyframe every 2s at 30fps. The phone may join late or drop a frame, and
            // without periodic IDRs it shows nothing until the next scene change.
            "key-int-max=60",
            "!", "h264parse", "config-interval=-1",
            "!", "video/x-h264,stream-format=byte-stream,alignment=au",
            "!", "fdsink", "fd=1", "sync=false",
        ]),
        takes_stdin: false,
        gives_stdout: true,
    }
}

/// The grid a screen grab is downsampled to, in cells. See [`screen_grab`] for why these numbers.
pub const GRAB_W: u32 = 96;
pub const GRAB_H: u32 = 54;

/// A PipeWire node → a tiny raw RGB grid on stdout, for screen-following bias lighting (T26 screen mode).
///
/// The native replacement for HyperHDR's screen grabber. `node_id` comes from Mutter's `ScreenCast`
/// via `RecordMonitor` on whichever connector is actually showing the desktop.
///
/// ## Why 96x54 and not the LED count
///
/// The strip's densest edge is the top, at 31 LEDs across the width, and the vertical edges are 18 each.
/// 96 gives every top LED 3 columns to average and every bottom LED exactly 3 (the bottom is 32 LEDs);
/// 54 gives each vertical edge's LEDs 3 rows. Averaging several cells per LED is the point — scaling
/// straight to 31x18 would hand each LED a single cell and make it a *sample* rather than an average, so
/// one bright pixel or a thin window border would swing a whole LED. It is also still tiny: 96x54 RGB is
/// 15,552 bytes a frame, so the pipe is never the cost.
///
/// ## `method=4` is load-bearing, and this is the subtle one
///
/// `videoscale`'s default is `bilinear`, described in its own enum as **2-tap**. Downsampling 1920x1080
/// to 96x54 with a 2-tap kernel reads *four* source pixels per output cell and ignores the other ~396 in
/// the block it claims to represent. That is not an average, it is a sparse sample, and for bias lighting
/// it shows up as colours that jitter as content moves by a pixel and that can miss a bright region
/// entirely. `method=4` is `bilinear2`, the **multi-tap** variant, whose kernel width scales with the
/// downscale factor — a real area average.
///
/// Measured on this machine (i5-8350U, UHD 620, capturing 1920x1080 HDMI-1, 200 frames each):
/// `method=1` cost 0.30 CPU-seconds, `method=4` cost 0.78 — 1.5 ms against 3.9 ms of one core per frame.
/// At the engine's 20 fps that is 7.8% of one core for a correct average against 3% for a wrong one, so
/// the cheaper option was not worth having.
///
/// ## Never a framerate in the caps
///
/// Same rule as [`mirror_out`], and it is not optional: Mutter advertises `framerate=0/1` and puts the
/// real ceiling in `maxFramerate`, so naming `framerate=20/1` here fails with `not-negotiated (-4)` and
/// blames the wrong element. The delivery rate is not ours to choose anyway — see the note below.
///
/// ## Frames arrive on damage, not on a clock
///
/// Mutter sends a buffer when the screen *changes*. Measured, capturing the same monitor twice: 200
/// frames took 5.4 s while the desktop was busy (37 fps) and 200 frames took 33.7 s while it was idle
/// (5.9 fps). So this pipeline's output rate is a property of what the user is doing, not of the
/// pipeline, and a consumer that treats "a frame arrived" as its clock will stall on a still screen.
/// The engine therefore drives its own 20 fps ticker and re-reads the newest frame — which it must do
/// regardless, because WLED reverts to its own effect `HOLD_SECS` after the last realtime packet.
pub fn screen_grab(node_id: u32) -> Spec {
    Spec {
        role: Role::ScreenGrab,
        program: GST.to_string(),
        args: args(&[
            "-q",
            "pipewiresrc", &format!("path={node_id}"),
            "do-timestamp=true",
            // No size and no framerate at the source: a physical monitor already has both, and asking
            // for a different size here fails to negotiate. Scaling belongs downstream.
            "!", "video/x-raw",
            // Multi-tap, for a true area average. See the note above — the default is a 4-pixel sample.
            "!", "videoscale", "method=4",
            // Convert *after* scaling, so the colour conversion runs on 96x54 rather than on 1920x1080.
            "!", "videoconvert",
            "!", &format!("video/x-raw,format=RGB,width={GRAB_W},height={GRAB_H}"),
            "!", "fdsink", "fd=1", "sync=false",
        ]),
        takes_stdin: false,
        gives_stdout: true,
    }
}

/// Raw PCM on stdin → the default audio sink, for phone-audio-on-the-laptop (`audio-in`).
///
/// ## Why `pw-play` and not `paplay` or GStreamer
///
/// All three are installed and all three work. The choice is about how many things are between the
/// socket and the speaker, because every one of them is a buffer:
///
/// * **`pw-play` talks to PipeWire directly** and takes the format on the command line
///   (`--raw --format=s16 --rate --channels`), reading the stream from `-`. One process, one
///   buffer, and `--latency` is a first-class option — which is the single number this feature
///   lives or dies by.
/// * **`paplay`** would work identically but reaches PipeWire through the `pipewire-pulse` shim,
///   so there is a second daemon and a second buffer in the path for no gain. Its
///   `--latency-msec` also asks Pulse for a *hint*, not the graph for a quantum.
/// * **GStreamer** would need `fdsrc ! rawaudioparse ! audioconvert ! pwaudiosink`, four elements
///   to describe a format that is already known and fixed on both ends. It buys resampling and
///   format conversion that a fixed 48 kHz s16 stereo contract does not need — and 48 kHz is
///   PipeWire's own default rate here, so there is nothing to resample.
///
/// ## `--latency=20ms`
///
/// Matched to the phone's 20 ms capture buffer, so the pipe carries roughly one frame at a time
/// rather than accumulating a queue. The default is 100 ms, which is 100 ms of delay added to a
/// budget that already contains the phone's capture buffer and the link — spent buying resilience
/// against underruns that, on a 158 Mbps 0.73 ms link, are not the risk. If audio does crackle on
/// Wi-Fi rather than USB, this is the number to raise, and it is deliberately the *only* thing that
/// would need to change.
///
/// `--volume=1.0` is explicit: `pw-play`'s stream volume multiplies the sink's, and a stream that
/// came up quiet for a reason nobody could see would be blamed on the capture end.
pub fn audio_in(rate: u32, channels: u32) -> Spec {
    Spec {
        role: Role::AudioIn,
        program: "pw-play".to_string(),
        args: args(&[
            "--raw",
            "--format=s16",
            &format!("--rate={rate}"),
            &format!("--channels={channels}"),
            "--latency=20ms",
            "--volume=1.0",
            // The media role, so this shows up in the volume mixer as something a person can
            // identify and turn down independently of the browser next to it.
            "--media-role=Music",
            "-P", "media.name=Orbit phone audio",
            // `-` is stdin. Named rather than defaulted because `pw-play` with no file argument
            // prints usage and exits, which would look exactly like a pipeline that died on its
            // first frame.
            "-",
        ]),
        takes_stdin: true,
        gives_stdout: false,
    }
}

/// The default sink's monitor → raw PCM on stdout, for laptop-audio-on-the-phone (`audio-out`).
///
/// ## Why `parec` and not `pw-record`, which is the obvious counterpart to `pw-play`
///
/// Because `pw-record --target=<sink>.monitor` **records silence without complaining**. Measured
/// against `parec` on the same playing tone: 0 non-zero bytes versus 22,931. That result is what
/// `tools/orbit-ambient.py` is built around, and it is the same capture this needs, so it is the
/// same answer — the fallout of getting it wrong is a stream that looks perfect from every counter
/// in the system and is inaudible.
///
/// `@DEFAULT_MONITOR@` is `parec`'s own name for "whatever the output currently is", and it
/// **follows a change** rather than resolving once: measured by switching the default sink to a
/// freshly created null sink mid-capture, `parec` moved from source 50 to source 1141 on its own,
/// no restart. So plugging in headphones or an HDMI display does not need this stream restarted —
/// which also means the phone hears whatever the laptop's speakers would have played.
///
/// ## `--latency-msec` is not optional
///
/// `parec`'s record buffer defaults to something near **two seconds**: it is tuned for recording a
/// file, where latency costs nothing and an underrun ruins the take. Leaving it alone puts two
/// seconds between the laptop making a sound and the phone playing it, which is not a
/// slightly-worse version of this feature but a different, useless one. 20 ms asks for one 20 ms
/// period in flight, matching both the framing and `audio_in`'s `pw-play --latency=20ms` at the
/// other end.
///
/// Measured with `--latency-msec` at 20, 10 and 5, the delivered rate is identical (2.90-2.94 s of
/// audio per 3.0 s of wall time), so the smaller numbers buy nothing and only narrow the margin
/// against an overrun. 20 it is.
///
/// The format is fixed rather than negotiated with the sink: `--format=s16le` is the wire contract
/// in `protocol::bulk`, and PipeWire converts from the sink's own s32le for free. `--rate` matches
/// PipeWire's 48 kHz here, so nothing resamples.
pub fn audio_out(rate: u32, channels: u32, latency_ms: u32) -> Spec {
    Spec {
        role: Role::AudioOut,
        program: "parec".to_string(),
        args: args(&[
            "--device=@DEFAULT_MONITOR@",
            "--raw",
            "--format=s16le",
            &format!("--rate={rate}"),
            &format!("--channels={channels}"),
            &format!("--latency-msec={latency_ms}"),
            // Named so this is identifiable in `pactl list source-outputs` — the first thing to
            // look at when the phone is silent, since it says whether the capture exists at all
            // and which source it landed on.
            "--client-name=Orbit",
            "--stream-name=Orbit audio to phone",
        ]),
        takes_stdin: false,
        gives_stdout: true,
    }
}

/// A running pipeline.
pub struct Pipeline {
    pub spec: Spec,
    child: Mutex<Option<Child>>,
    /// Last few stderr lines, kept so a failure can be explained after the fact.
    stderr_tail: Arc<Mutex<Vec<String>>>,
}

impl Pipeline {
    /// Spawn the pipeline. Stdin/stdout are piped only where the spec says so, because an
    /// unused pipe that nobody drains will eventually block the child.
    pub fn spawn(spec: Spec) -> anyhow::Result<Arc<Self>> {
        tracing::info!(role = spec.role.label(), "starting pipeline");
        // Logged at info, in full, on purpose. This line is the difference between a
        // reproducible problem and a mystery.
        tracing::info!("{}", spec.command_line());

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(if spec.takes_stdin { Stdio::piped() } else { Stdio::null() })
            .stdout(if spec.gives_stdout { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::piped())
            // Kill the child if this handle is dropped. A leaked gst-launch holding
            // /dev/video9 open makes the webcam permanently unavailable with no visible
            // cause, and the fix would be finding and killing a stray process.
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));

        if let Some(err) = child.stderr.take() {
            let tail = stderr_tail.clone();
            let role = spec.role;
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    // GStreamer's own noise is not worth a warning each; keep a bounded
                    // tail and surface it only when something asks why a stream failed.
                    let mut t = tail.lock().await;
                    if t.len() >= 20 {
                        t.remove(0);
                    }
                    t.push(line.clone());
                    drop(t);
                    // `erroneous pipeline` is matched explicitly because gst-launch reports a
                    // bad element or property as a *WARNING*, not an ERROR — and that is the most
                    // consequential failure there is: the pipeline never runs at all. Logging it
                    // at debug hid a missing-property mistake behind a symptom that looked like a
                    // network problem.
                    let serious = line.contains("ERROR")
                        || line.contains("not-negotiated")
                        || line.contains("erroneous pipeline")
                        || line.contains("no property")
                        || line.contains("no element");
                    if serious {
                        tracing::warn!(role = role.label(), "pipeline: {line}");
                    } else {
                        tracing::debug!(role = role.label(), "pipeline: {line}");
                    }
                }
            });
        }

        Ok(Arc::new(Self { spec, child: Mutex::new(Some(child)), stderr_tail }))
    }

    /// Take the stdin handle, for a caller that will feed this pipeline.
    pub async fn take_stdin(&self) -> Option<tokio::process::ChildStdin> {
        self.child.lock().await.as_mut()?.stdin.take()
    }

    pub async fn take_stdout(&self) -> Option<tokio::process::ChildStdout> {
        self.child.lock().await.as_mut()?.stdout.take()
    }

    pub async fn is_running(&self) -> bool {
        let mut guard = self.child.lock().await;
        match guard.as_mut() {
            None => false,
            Some(c) => matches!(c.try_wait(), Ok(None)),
        }
    }

    /// Whatever the pipeline last complained about. The reason string a UI shows when a
    /// stream stopped working (§3.2).
    pub async fn last_error(&self) -> Option<String> {
        let t = self.stderr_tail.lock().await;
        t.iter()
            .rev()
            .find(|l| {
                l.contains("ERROR")
                    || l.contains("not-negotiated")
                    || l.contains("erroneous pipeline")
                    || l.contains("no property")
                    || l.contains("no element")
            })
            .cloned()
            .or_else(|| t.last().cloned())
    }

    pub async fn stop(&self) {
        if let Some(mut c) = self.child.lock().await.take() {
            let _ = c.start_kill();
            // Bounded reap. A VA-API pipeline occasionally ignores SIGTERM; waiting forever
            // for it would hang whatever asked for the stop.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), c.wait()).await;
            tracing::info!(role = self.spec.role.label(), "pipeline stopped");
        }
    }
}
