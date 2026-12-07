# Orbit's browser extension

Per-tab media reporting and control, for Firefox and Chromium. It **augments** the daemon's MPRIS path;
it does not replace it.

* `src/content.js` — runs in the page. Reads the real `<video>`/`<audio>` state, executes commands on it.
* `src/background.js` — collapses per-frame reports into one per tab, bridges to the helper.
* `host/orbit-browser-host.py` — the native-messaging helper. **Holds the API token; the extension never
  does.** See [Security](#security).
* `manifests/` — one manifest per browser, because MV3's background key differs. See [Divergence](#manifest-v3-divergence).
* `install.sh` — installs the helper and its native-messaging manifest, and builds the unpacked extension.

Daemon side: `POST /browser/media` and `POST /browser/commands` in `daemon/src/automation/mod.rs`, merged
into the player list by `merge_browser_tabs` in `daemon/src/plugin/deskmedia.rs`.

---

## Why this exists

Measured against the live Firefox session with a YouTube video playing:

```
Metadata:  mpris:trackid, xesam:title, xesam:album, xesam:artist, xesam:url
           ^ no mpris:length, no mpris:artUrl
Position = 0          <- while PlaybackStatus is "Playing"
CanSeek  = true       <- claims seekability while withholding the position
```

So the phone showed a title over blank space: no progress bar (a bar with no duration has no proportion
to draw, and `ui/NowPlaying.kt` deliberately omits it rather than dimming it), no artwork, no playhead.

The important part is that **`DeskPlayer` already carries `position_us`, `position_at`, `length_us`,
`volume` and `art`, and the phone already renders every one of them when it is non-null.** They were
starved, not missing. One data source therefore lights up four features rather than four features being
built: timeline, album art, per-tab players, per-tab volume.

### What was measured after building it

Same laptop, Firefox 153.0.3, a locally served 95-second clip whose page publishes a full
`navigator.mediaSession`:

| | MPRIS said | the extension said |
|---|---|---|
| duration | `mpris:length 95000000` | `95000000` — agrees, and matches `ffprobe` |
| position | `Position 29000000` | `9591904` — both real |
| artwork | `file:///home/…/firefox-mpris/83550_0.png` | `http://…/art.png` |
| volume | `Volume 1.0` | `0.8`, then `0.4` and `0.8` for two tabs at once |
| players | **one**, for the whole browser | **two**, one per tab |

Two honest corrections to the brief, from that measurement:

1. **Firefox's MPRIS is not uniformly empty.** When a page publishes a complete `mediaSession`, Firefox
   153 does mirror `mpris:length`, a non-zero `Position` and an `mpris:artUrl` into MPRIS. The starved
   metadata is site-dependent — the YouTube measurement in the brief stands, but "Firefox publishes
   nothing" would be too strong.
2. **`mpris:artUrl` is a `file://` path inside Firefox's own profile directory**, which the phone cannot
   fetch. `plugin::deskmedia::artwork` already passes it through and documents that. The extension's
   `http(s)` URL is strictly better regardless of what MPRIS does.

What survives both corrections, and is the real reason the extension exists:

* **Per-tab anything is impossible without it.** MPRIS is one instance per browser *process*. Three tabs
  playing is one controller. This was verified live: two tabs, two players, independent playheads.
* **Per-tab volume is impossible without it.** MPRIS `Volume` stayed at `1.0` while the tab was actually
  at `0.3` — the same property for every tab in the browser.
* **The tab's own numbers are the ones the user is looking at**, whatever the browser chose to publish.

---

## Security

This is the security-sensitive decision in the whole task, so it is written down rather than improvised.

**The extension does not have the API token, and cannot reach the automation API at all.**

The automation API on `127.0.0.1:1799` requires an `X-Orbit-Token` header on every mutating route. That
token is equivalent to mains-relay control: `POST /esp/relay?relay=1` switches a real relay in the room.
The API's own documentation says loopback is not protection *because the browser is already on loopback*.

The obvious implementation — paste the token into the extension's options page, `fetch()` the API — was
rejected. It puts that credential inside the browser, the one process on this laptop that runs untrusted
code from the internet all day, and it re-opens exactly the threat the token was introduced to close.

Instead:

| | |
|---|---|
| Extension permissions | `nativeMessaging`, `storage`. **No `host_permissions`.** It cannot fetch `127.0.0.1` — nor anything else. |
| Who holds the token | `host/orbit-browser-host.py`, spawned by the browser over native messaging, running as the user. It reads `~/.local/state/orbit/api_token` (mode 0600). |
| What the helper will do | POST to `127.0.0.1:1799` on exactly two paths, both constants in the file. The host, port and paths cannot be influenced by any message from the extension. |
| What it sends | A payload **rebuilt** field by field from an allowlist (`sanitize`), not forwarded. Unknown keys cannot survive a construction that never reads them. Strings capped, numbers clamped, tab count capped, `url`/`art` restricted to `http`/`https`. |
| What it never does | Write the token to stdout, log it, or send it back to the extension. |

So the authority the extension holds is exactly *"report media state for a browser, and collect media
commands for that browser"*. A fully compromised extension cannot flip a relay, change a profile, read
the clipboard, or send a file.

Nothing on the daemon was loosened to accommodate it: no `Access-Control-*` header was added, no route
became public, `/browser/*` needs the token like everything else, and `GET` on it is still refused. The
one server change was splitting `integration::http`'s single 8-second connection budget into an
8-second *read* timeout and a 45-second *handler* timeout, so the long poll can hold a complete request
open. Reading is still bounded exactly as it was.

### The cost of this choice, stated

* An extra process per browser (a ~350-line Python script, idle except for one long poll).
* The daemon cannot push to the extension, so control flows through a long poll rather than a socket.
  Measured latency is still milliseconds — the poll returns the instant something is queued.
* Anyone who can already run code as this user can read the token file directly. That was true before and
  is not what this defends against. What it defends against is *the browser* being the weak point.

### What still goes to the daemon

A report carries the page URL, because `plugin::deskmedia::artwork` derives cover art from it. **The URL
is not forwarded to the phone** — `DeskPlayer` has no URL field; it appears only in the daemon's local
snapshot. For tabs that should not be reported at all:

```js
// from the extension's console (about:debugging -> Inspect)
browser.storage.local.set({ ignoreHosts: ["bank.example", "webmail.example"] })
```

Matched as a domain suffix, so one entry covers subdomains.

---

## Installing

```sh
./install.sh              # Firefox
./install.sh chromium ID  # Chromium, with the id from chrome://extensions
```

Then, in Firefox: `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on** → pick
`build/firefox/manifest.json`.

**Release Firefox refuses unsigned extensions permanently**, and no pref changes that on a release build.
The three real options:

1. **Temporary load** (above). Works on release Firefox with no signing, and is **lost on restart**. Fine
   for development; not an install.
2. **Sign it on addons.mozilla.org as an *unlisted* add-on.** AMO returns a signed `.xpi` that release
   Firefox installs permanently, without the add-on being published or listed. This is the path to an
   actual install and needs an AMO account. **Not done — it needs the user's account.**
3. Developer Edition / Nightly / ESR with `xpinstall.signatures.required=false`. Not this laptop's
   browser.

Chromium takes the unpacked directory directly with Developer mode on, permanently.

### Verifying it is working

```sh
orbitctl snapshot | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["deskmedia"]["browser_extension"], indent=2))'
curl -s http://127.0.0.1:1799/limitations | python3 -m json.tool   # names it when it is *not* reporting
```

The helper logs to stderr, which the browser collects — `about:debugging` → Inspect → Console for the
extension's side of it. The daemon logs one `info` line per report:

```sh
grep browser ~/.local/state/orbitd.log | sed 's/\x1b\[[0-9;]*m//g' | tail
```

(The log has ANSI colour codes between fields; without the `sed` a `field=value` grep silently finds
nothing.)

---

## How it behaves

### It does not poll the page

`position_us` is paired with `position_at` precisely so a consumer can extrapolate. The extension matches
that:

* Reports go out on **state changes** — `play`, `pause`, `ended`, `seeked`, `volumechange`,
  `durationchange`, `loadedmetadata`, `ratechange`, `emptied` — debounced 300 ms so one play press is one
  report.
* Plus a **25-second heartbeat**, which also corrects drift (an ad break, a stall, a rate change) and
  proves liveness against the daemon's 90-second expiry.
* `timeupdate` fires four times a second and is deliberately **not** reported.
* An unchanged report is dropped at three separate points — content script, background page, daemon — so a
  paused tab's heartbeat costs nothing on the phone's link.
* The daemon does not re-stamp `position_at` for an unchanged report, or a paused tab's playhead would
  appear to creep as the phone extrapolated from a fresher anchor.

### The merge, and the MPRIS fallback

Per *browser*, not per field:

* A browser with live tab reports has **its own MPRIS entry superseded** by those tabs.
* Every other MPRIS player — VLC, mpv, Spotify — is untouched. That is the whole point.
* When the extension stops reporting (not installed, browser closed, helper crashed) the tab set expires
  after 90 s and the browser's MPRIS entry **comes back on its own**. Degrading to the old, narrower media
  card is the failure mode; losing the player is not.

### Named limitations

* **`next`/`previous` are routed to MPRIS, not to the page.** There is no web API that tells an extension
  whether a page registered a `nexttrack` handler, so the alternative was clicking site-specific buttons
  from a hardcoded table of CSS selectors — fragile, and wrong for every site not in the table. The
  browser already forwards MPRIS `Next` to the page's media session correctly. Since MPRIS is per
  process, it lands on whichever tab the browser considers its *active* media session, which is usually
  but not always the tab asked about. `can_next`/`can_previous` are copied from the browser's MPRIS entry,
  so when there is no MPRIS player to route through the phone gets no button rather than a dead one.
* **A muted tab reports volume 0.0**, not "0.8 that you cannot hear", and a `volume` command unmutes on
  the way past — the same choice `set_master_volume` already makes for the sink.
* **Decorative media is skipped**: shorter than 5 s, or a short muted loop, or never audible. A CSS
  background video is not something anyone wants a remote for. A video the user muted *after* playing it
  keeps its player.
* **One player per tab, not per element.** A page with several videos reports the most interesting one:
  playing beats paused, then longer beats shorter.
* **Iframes**: the content script runs in all frames and the background page picks one frame per tab, by
  the same rule. Commands go to the frame whose report won, not to whichever frame connected last.

---

## Manifest V3 divergence

Both browsers get MV3; only the background key differs, so there are two manifests and no build-time
`#ifdef`.

| | Firefox | Chromium |
|---|---|---|
| background | `"scripts": [...]` — an event page. Firefox release does not support `background.service_worker`. | `"service_worker": "..."` — Chrome MV3 rejects `scripts`. |
| id | `browser_specific_settings.gecko.id`, needed for native messaging to be allowed | derived at load; `install.sh` takes it as an argument |
| manifest allowlist key | `allowed_extensions` | `allowed_origins` |
| install | signing required (see above) | unpacked directory, permanently |

Both background contexts are terminated when idle and restarted on demand. Everything reconnects: the
content script re-opens its port, the background page re-connects the native host, and the helper's empty
long-poll return doubles as the message that keeps a Chromium service worker's idle timer from firing.

`install.sh` writes the Firefox native-messaging manifest to **both** `~/.mozilla/native-messaging-hosts/`
and `~/.config/mozilla/native-messaging-hosts/`. Fedora's Firefox 153 keeps its profile under
`~/.config/mozilla` (XDG base directories) while the traditional path is `~/.mozilla`, and which one a
given build reads has changed between releases. Two small files beats an hour of "the host is not there".

---

## Wire format

`POST /browser/media`, token required. A report is the **complete** tab set for that browser, so a closed
tab needs no message of its own and an empty array means "nothing is playing here".

```json
{
  "browser": "firefox",
  "tabs": [{
    "tab_id": 1,
    "url": "https://www.youtube.com/watch?v=…",
    "site": "youtube.com",
    "title": "…", "artist": "…", "album": "…", "art": "https://…",
    "status": "Playing",
    "position_us": 9591904,
    "length_us": 95000000,
    "volume": 0.8,
    "muted": false,
    "can_seek": true
  }]
}
```

`length_us: 0` means unknown — a live stream, or metadata that has not loaded — exactly as it does in
MPRIS, and it is what makes the phone leave the progress bar out instead of drawing a meaningless one.
`position_at` is **not** sent: the daemon stamps it on receipt, because the hop is loopback and
sub-millisecond and its own clock is immune to a browser whose idea of the time is wrong.

`POST /browser/commands?after=N&wait=20`, token required. A long poll: it returns the instant something is
queued, so a pause pressed on the phone reaches the page in milliseconds. Omitting `after` means "I have
just connected" and returns the current sequence with no commands — replaying a backlog would pause a
video the moment the browser opened.

```json
{"seq": 3, "commands": [{"seq": 3, "browser": "firefox", "tab_id": 1, "action": "seek", "value": 70000}]}
```

`action` is one of `play`, `pause`, `toggle`, `stop`, `seek`, `volume` — a fixed set of `&'static str` on
the daemon side, so nothing arbitrary can be forwarded into a page. `value` is milliseconds for `seek`, a
0.0–1.0 level for `volume`, unused otherwise. A command not collected within 20 s is dropped rather than
delivered late.

---

## Testing it without an AMO account

`about:debugging` needs a click. To drive it from a script instead, Firefox's remote debugging protocol
takes a temporary add-on the same way `web-ext run` does — which works on release Firefox and needs no
signing:

```sh
firefox --profile /tmp/p --no-remote --new-instance --start-debugger-server 6080 URL
# then, over the RDP socket: {"to":"root","type":"getRoot"} -> addonsActor
#                            {"to":<addonsActor>,"type":"installTemporaryAddon","addonPath":"…/build/firefox"}
```

with `devtools.debugger.remote-enabled=true` and `devtools.debugger.prompt-connection=false` in the
profile. `MOZ_HEADLESS=1` works and keeps it off the user's screen; media still decodes and
`currentTime` still advances. That is how the numbers in [What was measured](#what-was-measured-after-building-it)
were taken.
