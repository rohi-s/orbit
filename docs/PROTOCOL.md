# ORBIT WIRE PROTOCOL

Normative reference for the plugin message bodies. `daemon/src/protocol/mod.rs` and
`android/.../Protocol.kt` both implement this; when they disagree, **this file is the
contract** and the disagreement is a bug in one of them.

Transport, framing and the handshake are described in `protocol/mod.rs` and are not
repeated here. In short: UDP announce on 5290 → TCP connect-back → mutual TLS with the
announcer as TLS *server* → newline-delimited JSON, one `Packet` per line.

Everything below is the `body` of a `Packet::Plugin { plugin, body }`.

## Conventions

* **`op` is the discriminator** inside every plugin body. A body without a recognised
  `op` is ignored with a log line, never an error — that is what lets the two halves
  ship independently (§1.3).
* **Unknown fields are ignored** on both sides. Adding a field is never a breaking
  change; changing the meaning of one is.
* **Times are Unix milliseconds** unless the field name ends `_secs`.
* **Ids are opaque strings** chosen by the originator. Never parse them.
* **Absent means unknown, not zero.** A field that could not be measured is omitted or
  `null`. This is §4.2 applied to the wire: a plausible-looking zero is worse than a gap.

---

## `clipboard`

Symmetric. Either side may send at any time.

```json
{ "op": "text", "text": "…", "at": 1750000000000 }
```

`at` is optional. A receiver de-duplicates against its own most recent entry, so an echo
of a value that just arrived is harmless and does not need suppressing on the wire.

Legacy: a body with a bare `text` key and no `op` is accepted as `op:"text"`. The first
implementation sent that shape and phones in the wild still do.

---

## `media`

Phone → laptop state, laptop → phone commands. On Android this needs
`NotificationListenerService` access, because `MediaSessionManager.getActiveSessions()`
is gated on the same grant as notification reading — one permission, two features.

**Phone → laptop:**

```json
{ "op": "state",
  "sessions": [
    { "key": "com.spotify.music/0",
      "package": "com.spotify.music",
      "app_name": "Spotify",
      "title": "…", "artist": "…", "album": "…",
      "duration_ms": 215000,
      "position_ms": 61000,
      "position_at": 1750000000000,
      "playing": true,
      "can_seek": true,
      "volume": 9, "volume_max": 15,
      "art_png_b64": "…"
    }
  ] }
```

`position_ms` paired with `position_at` lets the laptop extrapolate a moving progress bar
without either side polling — the single most bandwidth-relevant decision in this plugin.
`art_png_b64` is sent **once per `key` change**, never on every state update; it is a
downscaled PNG ≤ 64 KiB.

**Laptop → phone:**

```json
{ "op": "command", "key": "…", "action": "play|pause|toggle|next|previous|stop|seek|volume",
  "value": 61000 }
```

`value` is milliseconds for `seek` and an absolute volume index for `volume`. Omitted for
the rest. `key` may be omitted to address whichever session is currently playing.

---

## `notification`

Phone → laptop posts, laptop → phone dismissals and action invocations.

**Phone → laptop:**

```json
{ "op": "post",
  "key": "0|com.whatsapp|1|null|10123",
  "package": "com.whatsapp",
  "app_name": "WhatsApp",
  "title": "…", "text": "…", "sub_text": "…",
  "when": 1750000000000,
  "ongoing": false,
  "clearable": true,
  "android_category": "msg",
  "android_importance": 4,
  "group": "…",
  "icon_png_b64": "…",
  "actions": [ { "index": 0, "title": "Reply", "is_reply": true } ] }
```

```json
{ "op": "removed", "key": "…" }
```

**Laptop → phone:**

```json
{ "op": "dismiss", "key": "…" }
{ "op": "activate", "key": "…" }
{ "op": "action", "key": "…", "index": 0 }
{ "op": "reply", "key": "…", "index": 0, "text": "…" }
{ "op": "sync_request" }
```

`sync_request` asks the phone to re-post everything currently in its shade. The daemon
sends it on every session open, because the phone's listener service is killed and
restarted independently (§3.4) and the laptop must be able to resync without the user
doing anything.

### Categorisation (§6, T8)

Categorisation is **laptop-side only** and never appears on the wire. The phone reports
facts (`android_category`, `android_importance`, `ongoing`); the daemon assigns a class.
The rule from the plan: **collect and label first, demote only, never hide.** A
categorised-wrong notification must still be reachable, so the classes affect ordering
and presentation, not existence.

---

## `filetransfer`

Symmetric. Chunked over the control session today; the `op` vocabulary is deliberately
transport-agnostic so moving bulk to a second TLS connection (§2.2's two-plane split) is
an implementation change on both ends and not a protocol change.

```json
{ "op": "offer", "id": "…", "name": "photo.jpg", "size": 2411920,
  "mime": "image/jpeg", "sha256": "…", "chunk_size": 65536 }

{ "op": "accept", "id": "…", "offset": 0, "name": "photo.jpg" }
{ "op": "reject", "id": "…", "reason": "no space in ~/Downloads/Orbit" }

{ "op": "chunk", "id": "…", "seq": 0, "offset": 0, "data": "<base64>" }

{ "op": "done", "id": "…", "sha256": "…" }
{ "op": "cancel", "id": "…", "reason": "…" }
{ "op": "error", "id": "…", "reason": "…" }
{ "op": "progress", "id": "…", "received": 131072 }
```

Rules that matter:

* **`accept.name` is the name the receiver actually used.** A receiver reduces `name` to
  a basename before using it as a path — `../../tmp/x` becomes `x` inside the destination
  directory — so a sender cannot know where its file went without being told. Optional and
  additive; a receiver that omits it is not broken, but one that rewrites a name silently
  is unhelpful. Receivers must also log the rewrite: a peer asking for a path outside the
  destination is either buggy or hostile, and either way it should be visible.
* **A stalled inbound transfer is abandoned after ~90s of silence,** with an `error` sent
  to the sender. A partial with bytes in it is kept (it is the resume mechanism); an empty
  one is deleted, because there is nothing to resume and litter in the destination
  directory is what makes people stop trusting it.
* **`accept.offset` is how resume works.** A receiver that already holds a partial file
  for this `id` (or the same `name`+`size`+`sha256`) answers with the byte count it has,
  and the sender starts there. An offset it cannot honour must be answered with `error`,
  never silently ignored.
* **`sha256` in `offer` is optional, in `done` it is required.** Hashing a large file
  before sending costs a full read on a phone; hashing while streaming costs nothing.
  So the sender hashes as it goes and states the result at the end. The receiver
  verifies and deletes on mismatch.
* **base64 costs 33%.** `chunk_size` is 64 KiB, giving ~87 KiB lines. This is fine for
  documents and photos and is not the plan for video; that is what the bulk plane is for.
* **`progress` is advisory** and rate-limited to ~2/second. Never required for
  correctness — the sender must not wait for it.
* Receivers write to `<name>.part` and rename on verified completion, so an interrupted
  transfer is never mistaken for a finished file.

---

## The bulk plane

Video does not ride the control session. Base64 inside newline-JSON costs 33% — measured at
33.6% on a real 4 MB round trip — which is acceptable for a photo and not for a 6 Mbps stream
on a ~13 Mbps link.

A bulk connection is opened exactly like a control one: same port, same mutual TLS, same
pinned certificate. **The plane is chosen by the first line the opener sends.**

```json
{ "type": "bulk_open", "device_id": "…",
  "stream": "webcam" | "mirror-in" | "mirror-out" | "audio-in" | "audio-out",
  "width": 720, "height": 1600, "fps": 30,
  "sample_rate": 48000, "channels": 2 }
```

`sample_rate` and `channels` replace the geometry for the two audio kinds, which have none. Both
default to 48000/2 when absent, so a peer that predates them is not refused; the geometry fields
are ignored for audio rather than defaulted, so `orbitctl streams` does not report a sound stream
as 720x1600@30.

The answer is `{ "type": "bulk_accept", "ok": true, "reason": "" }`. After that the connection
carries **binary frames**: a 4-byte big-endian length followed by that many bytes, one frame
per H.264 access unit. A zero-length frame is a legal keep-alive.

**The trap.** The listening side writes its own `identity` packet immediately after the TLS
handshake — before it has read anything, and therefore before it knows which plane this
connection is. So an opener always reads an `identity` line *first*, and `bulk_accept` is the
second line. Read the accept from the wrong line and a working stream looks like a refusal
with no reason attached.

Direction is fixed per stream kind, and getting it backwards deadlocks both ends waiting for
each other's first frame:

| Stream | Opener | Meaning |
|---|---|---|
| `webcam` | sends | phone camera → the laptop's `/dev/video9` |
| `mirror-in` | sends | phone screen → a window on the laptop |
| `mirror-out` | **receives** | a laptop screen or virtual monitor → the phone |
| `audio-in` | sends | the phone's playback audio → the laptop's default sink |
| `audio-out` | **receives** | the laptop's output audio → the phone's speaker |

The audio kinds carry **raw little-endian 16-bit PCM at the negotiated rate**, not H.264 and not a
codec: one frame is one capture period, 3840 bytes at 48 kHz stereo. Uncompressed is the point.
Every codec that would save the 1.536 Mbps buys the saving with algorithmic delay, and these two
streams exist to be listened to in real time next to the machine making the sound. A frame must
contain a whole number of samples — the receiver hands it straight to a mixer that will not accept
half of one.

`audio-out` additionally **does not send digital silence**: after half a second of bit-exact zeros
the sender drops frames and falls back to the keep-alive, because the laptop's sink monitor
delivers zeros at the full rate rather than going quiet (measured: 2.94 s of zeros in 3.02 s of wall
time on an idle desktop). A receiver therefore has to treat a gap as silence, which is what an
underrunning audio track does anyway.

There is deliberately no retransmission, reordering or FEC. This is TCP, which already
guarantees order and delivery; the failure that matters on a congested link is latency, and
the answer to that is dropping frames at the encoder, not buffering them.

## `input` (T23)

Laptop ← phone. Keyboard, pointer and touch injected into the compositor.

**Off by default and it stays off until a human turns it on.** This is the only plugin that
takes control rather than moving information, so every event is refused with a reason until
`orbitctl input on` (or the equivalent UI action) has been used. Events are also rate-limited to
500/second — far above human input, far below what would make the desktop unrecoverable.

```json
{ "op": "key", "keysym": 97, "pressed": true }
{ "op": "text", "text": "hello" }
{ "op": "pointer", "mode": "relative", "dx": 4.0, "dy": -2.0 }
{ "op": "pointer", "mode": "absolute", "x": 960.0, "y": 540.0 }
{ "op": "button", "button": 272, "pressed": true }
{ "op": "scroll", "axis": 0, "steps": 1 }
{ "op": "touch", "action": "down" | "motion" | "up", "slot": 0, "x": 100.0, "y": 100.0 }
```

* **`keysym`, not a keycode.** X11 keysyms: ASCII and Latin-1 map to themselves, anything above
  uses `0x01000000 + codepoint`, and Tab/Return/Backspace have dedicated values
  (`0xff09`/`0xff0d`/`0xff08`). Keysyms are used because `keyd` is running on this laptop and
  remaps keys *below* the compositor while injection happens *above* it — so a raw keycode
  produces a different result from physically pressing the same key, silently, and only for the
  keys keyd touches. A keycode op is deliberately not offered on the wire.
* **`button` is an evdev code**: 272 = left, 273 = right, 274 = middle.
* **Absolute coordinates are stream pixels** — the same space as the video frames the peer is
  looking at, so a tap maps to the pixel that was tapped. They require a session opened with a
  screencast association; a relative-only session refuses them and says so.
* **`text` is capped at 4096 characters.** Typing is paced deliberately (~8 ms per character)
  because applications that read input on a frame boundary drop characters from a faster burst,
  producing text that is subtly wrong rather than obviously broken. A megabyte of text would
  therefore hold the session for hours.
* **`scroll` with `steps: 0` is rejected by the compositor**, not by Orbit. Worth knowing: it
  looks like the plugin refusing a valid event.

## `plugin-cost` (T9, Foundation 3)

Phone → laptop. This is the plugin that stops §4's performance matrix from being a table
of nulls, and it is held to §4.2's standard: **every figure here is measured, or absent.**

```json
{ "op": "report",
  "uptime_secs": 3600,
  "app": {
    "tx_bytes": 148231, "rx_bytes": 20114,
    "tx_bytes_per_hour": 148231, "rx_bytes_per_hour": 20114,
    "rss_bytes": 41295872,
    "cpu_secs": 12.4,
    "wakelock_secs": 0
  },
  "plugins": {
    "battery-phone": { "tx_bytes": 1800, "rx_bytes": 0,
                       "packets": 12, "wakelock_secs": 0 }
  },
  "current": {
    "connected_ma": -142.0, "connected_samples": 91,
    "idle_ma": -128.0, "idle_samples": 74,
    "attributable_ma": 14.0
  } }
```

* `app.tx_bytes`/`rx_bytes` come from `TrafficStats.getUidTxBytes(myUid())`, which is
  readable for one's own UID without any permission. This is a **whole-app** figure and
  includes TLS overhead, which is why it is reported alongside the per-plugin counters
  rather than instead of them: the difference between the sum and the total *is* the
  framing overhead, and that is worth being able to see.
* `plugins.*.tx_bytes` is counted at the point of send, per plugin id. Attributable by
  construction.
* `current` is the only derived block, and it is a **controlled A/B, not a model**:
  `BATTERY_PROPERTY_CURRENT_NOW` is sampled while the screen is off, bucketed by whether
  the Orbit link was up, and `attributable_ma` is the difference of the two means.
  Reported only once both buckets have ≥ 60 samples; until then every field is absent and
  the daemon reports `phone_ma: null`. A null here means "not yet calibrated", and the
  cost report says exactly that.

The laptop maps this onto `PluginCost.phone_ma` by apportioning `attributable_ma` across
plugins by measured bytes — and labels it as apportioned, because it is.

**Laptop → phone:** `{ "op": "request" }` asks for a report immediately.

## `purpose` on a file offer

One transfer mechanism serves several features. `offer` may carry a `purpose`, and the receiver
decides what the bytes are *for*:

| `purpose` | what the receiver does |
| --- | --- |
| absent or `"file"` | Files it. `~/Downloads/Orbit/` on the laptop, `Download/Orbit/` on the phone. |
| `"scan"` | Runs it through the document scanner, producing a deskewed image and a searchable PDF. |
| `"clipboard"` | Puts it on the clipboard, *after* the sha256 verifies. |

`purpose: "scan"` may additionally carry a **`doc_id`**, which makes the file a *page of a document*
rather than a document in itself:

* **without `doc_id`** — scanned on arrival and written straight to `~/Downloads/Orbit`. This is the
  original behaviour and is unchanged, so an older phone keeps working.
* **with `doc_id`** — the page joins a draft named by that id. Pages are auto-detected but nothing is
  finalised: edges, rotation, colour mode and page order stay editable until the draft is finished,
  which is the whole reason a draft exists.

Pages of one document are sent **as they are captured**, not batched at the end, so the transfer
overlaps the capture and a ten-page document does not finish with a ten-page wait. They may therefore
arrive concurrently and in any order — the receiver must serialise its own draft bookkeeping, and page
*order* is a property the user sets afterwards rather than something the arrival sequence decides.

`doc_id` becomes a directory name on the receiver, so it is untrusted input on a path: sanitise it.

An unknown `purpose` must be treated as `"file"`. A receiver that rejected offers it did not
recognise would break every time the other side gained a feature first.

`"clipboard"` has one hard ordering requirement: the clipboard entry is set only after the transfer
has verified and the file has been published under its final name. A clipboard pointing at a
half-written `.part` file is a paste that silently yields a truncated image, which is exactly what the
`.part` convention exists to prevent.

Chunking, resume, hash verification and the stall sweep are therefore implemented once, and a new
feature that moves bytes should add a `purpose` rather than a second transfer path.

### Why clipboard images are manual, and why one direction is asymmetric

Text syncs by itself; images do not. A clipboard image is routinely several megabytes, and copying a
screenshot should not quietly spend the phone's data allowance. So the laptop sends an image only when
asked — `orbitctl copy-image`.

The phone-to-laptop direction is not symmetric, and the reason is a platform rule rather than a
missing feature: since Android 10 an app cannot read the clipboard unless it holds focus or is the
default input method. A background service therefore *cannot* watch the phone's clipboard for images.
Sharing an image to Orbit is the working path in that direction.
