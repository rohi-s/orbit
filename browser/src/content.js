// Orbit browser extension — the part that runs inside the page.
//
// It reads real numbers off the page's own <video>/<audio> element and executes commands on it. Every
// value here is one that Firefox's MPRIS implementation either withholds or cannot express:
//
//   video.currentTime   MPRIS Position is 0 on Firefox, permanently, while PlaybackStatus is "Playing"
//   video.duration      no mpris:length at all, so the phone has no proportion to draw a bar with
//   artwork             no mpris:artUrl at all
//   video.volume        MPRIS Volume is per browser *process*; this is per tab
//   per-tab identity    MPRIS publishes one instance per browser; three tabs playing is one controller
//
// ## It does not poll the page
//
// Reports go out on state changes plus a slow heartbeat, and each one carries a position with the
// moment it was true. The daemon pairs it as (position_us, position_at) — a shape the wire format
// already had — and the phone extrapolates the playhead from that pair. Nothing anywhere reads
// currentTime thirty times a second to move a progress bar.
//
// ## It talks to the background over a long-lived port, not tabs.sendMessage
//
// Which is why the manifest needs no "tabs" permission: the port's sender already identifies the tab,
// commands come back down the same port, and the port disconnecting *is* the tab closing or navigating,
// so there is no cleanup to get wrong.

(() => {
  "use strict";

  // Slow on purpose. A playing tab sends one of these every 25s so the daemon knows the extension is
  // alive (it expires a browser's tabs after 90s); it is not how the progress bar moves.
  const HEARTBEAT_MS = 25_000;
  // Long enough to collapse the burst a single play press emits — play, timeupdate, volumechange,
  // durationchange — into one report.
  const DEBOUNCE_MS = 300;
  // Below this, a media element is decoration: a sting, an autoplaying preview, a CSS background video.
  const MIN_INTERESTING_SECONDS = 5;
  const RECONNECT_MS = 2_000;

  const api = typeof browser !== "undefined" ? browser : chrome;

  /** Elements that have been audible at least once, so muting a video does not lose the player. */
  const everAudible = new WeakSet();
  /** Elements already wired up, so the MutationObserver does not attach duplicate listeners. */
  const wired = new WeakSet();

  let port = null;
  let debounce = null;
  let heartbeat = null;
  let lastSent = "";

  // ── reading the page ──────────────────────────────────────────────────────────────────────────

  function isInteresting(el) {
    if (!el || !el.isConnected) return false;
    const d = el.duration;
    // A live stream reports Infinity, and NaN means metadata has not arrived. Both are "not short".
    const longEnough = !Number.isFinite(d) || d >= MIN_INTERESTING_SECONDS;
    const started = el.currentTime > 0 || !el.paused;
    // A short looping muted clip is a decorative background, not something anyone wants a remote for.
    const decorative = el.loop && Number.isFinite(d) && d < 30;
    return started && longEnough && !decorative && (everAudible.has(el) || !el.muted);
  }

  /**
   * The one element this tab is about.
   *
   * Playing beats paused, then longer beats shorter. A page with a paused main video and an autoplaying
   * sidebar clip would otherwise report the sidebar, which is the wrong answer on every news site.
   */
  function primary() {
    const all = [...document.querySelectorAll("video, audio")].filter(isInteresting);
    if (!all.length) return null;
    return all.sort((a, b) => {
      const playing = Number(!b.paused) - Number(!a.paused);
      if (playing) return playing;
      const da = Number.isFinite(a.duration) ? a.duration : Infinity;
      const db = Number.isFinite(b.duration) ? b.duration : Infinity;
      return db - da;
    })[0];
  }

  /**
   * Title, artist, album and artwork from the page's own media session, which is where a site puts the
   * good version of all four.
   *
   * Wrapped in try/catch and given a real fallback rather than assumed to work: a content script sees
   * `navigator` through a wrapper, and one browser refusing to hand over a MediaMetadata object must
   * degrade to the document title, not throw away the whole report.
   */
  function fromMediaSession() {
    try {
      const m = navigator.mediaSession && navigator.mediaSession.metadata;
      if (!m) return null;
      let art = null;
      let bestArea = -1;
      for (const image of m.artwork || []) {
        // "512x512" or "any". Pick the largest, because this fills a card on a phone.
        const area = (image.sizes || "")
          .split(/\s+/)
          .map((s) => s.split("x").reduce((w, h) => Number(w) * Number(h), 1))
          .reduce((a, b) => Math.max(a, b || 0), 0);
        if (image.src && area > bestArea) {
          bestArea = area;
          art = image.src;
        }
      }
      return {
        title: m.title || null,
        artist: m.artist || null,
        album: m.album || null,
        art,
      };
    } catch (e) {
      return null;
    }
  }

  /** `<meta property="og:...">`, the fallback for a page with no media session. */
  function meta(name) {
    const el =
      document.querySelector(`meta[property="${name}"]`) ||
      document.querySelector(`meta[name="${name}"]`);
    const v = el && el.getAttribute("content");
    return v && v.trim() ? v.trim() : null;
  }

  function report() {
    const el = primary();
    if (!el) return null;
    if (!el.muted && el.volume > 0) everAudible.add(el);

    const session = fromMediaSession() || {};
    const d = el.duration;
    // 0 means "not known", exactly as it does in MPRIS. A live stream's Infinity and a not-yet-loaded
    // NaN are both genuinely unknown, and sending 0 lets the phone leave the progress bar out rather
    // than draw one with no proportion — which is what ui/NowPlaying.kt already does.
    const lengthUs = Number.isFinite(d) && d > 0 ? Math.round(d * 1e6) : 0;
    const t = el.currentTime;

    return {
      tab_id: null, // filled in by the background page, which is the only side that knows it
      url: location.href,
      site: location.hostname.replace(/^www\./, ""),
      title: session.title || meta("og:title") || document.title || null,
      artist: session.artist || meta("og:site_name") || null,
      album: session.album || null,
      art: session.art || meta("og:image") || null,
      status: el.ended ? "Stopped" : el.paused ? "Paused" : "Playing",
      position_us: Number.isFinite(t) && t > 0 ? Math.round(t * 1e6) : 0,
      length_us: lengthUs,
      volume: Number.isFinite(el.volume) ? el.volume : null,
      muted: !!el.muted,
      // Reported, never assumed. Firefox's MPRIS claims CanSeek for everything, which is how a live
      // stream ended up with a seek bar on the phone that did nothing.
      can_seek: lengthUs > 0 && !!el.seekable && el.seekable.length > 0,
    };
  }

  // ── sending ───────────────────────────────────────────────────────────────────────────────────

  // ── which tab the user is actually looking at ─────────────────────────────────────────────────
  //
  // Sent separately from the media report, because `report()` returns null on a page with no
  // <video>/<audio> — and the tab you want to send to your phone is usually an article, not a video.
  //
  // A content script reading `location.href` of **its own page** needs no permission: it is already
  // running there. Asking the background page instead would mean `tabs.query` plus the `tabs`
  // permission, which would widen what this extension can do from "report media, collect media
  // commands" to "read every tab's address" — for a feature that only ever needs the one in front of
  // you. See browser/README.md §Security.
  function sendHere() {
    if (!port || !document.hasFocus()) return;
    try {
      port.postMessage({
        type: "here",
        url: location.href,
        title: document.title || null,
      });
    } catch (e) {
      // The port is gone; the reconnect path below deals with it.
    }
  }

  window.addEventListener("focus", sendHere);
  document.addEventListener("visibilitychange", sendHere);

  function send(force) {
    const r = report();
    const body = JSON.stringify(r);
    // A heartbeat that says exactly what the last one said is not worth a message. The daemon
    // deduplicates too, but not sending is cheaper than not publishing.
    if (!force && body === lastSent) return;
    if (!port) return;
    try {
      port.postMessage({ type: "media", tab: r });
      // Set only after the message is away. Recording it first meant that a post which failed because
      // the background page had just been terminated was never retried — the report was considered sent
      // and the next identical heartbeat was deduplicated against it.
      lastSent = body;
    } catch (e) {
      port = null;
      connect();
    }
  }

  function schedule() {
    clearTimeout(debounce);
    debounce = setTimeout(() => send(false), DEBOUNCE_MS);
  }

  // ── page events ───────────────────────────────────────────────────────────────────────────────

  // Capture phase on the document, because media events do not bubble but capture still reaches
  // listeners on an ancestor. This is what catches an element created after the script ran — a
  // player injected by a single-page app long after document_idle.
  for (const type of [
    "play",
    "pause",
    "ended",
    "seeked",
    "volumechange",
    "durationchange",
    "loadedmetadata",
    "ratechange",
    "emptied",
  ]) {
    document.addEventListener(type, schedule, true);
  }

  // `timeupdate` is deliberately absent from that list. It fires about four times a second, and
  // reporting it would be exactly the high-frequency polling that the (position_us, position_at) pair
  // exists to make unnecessary. Drift — an ad break, a stall, a playback-rate change — is corrected by
  // the 25s heartbeat instead, which re-reads the position and only sends if it disagrees with the last
  // report. That is one message per 25s per playing tab rather than four per second.

  new MutationObserver(() => {
    for (const el of document.querySelectorAll("video, audio")) {
      if (!wired.has(el)) {
        wired.add(el);
        schedule();
      }
    }
  }).observe(document.documentElement, { childList: true, subtree: true });

  // ── commands ──────────────────────────────────────────────────────────────────────────────────

  function apply(cmd) {
    const el = primary();
    if (!el) return;
    switch (cmd.action) {
      case "play":
        // A rejected promise here means the page has no autoplay permission. Caught rather than left
        // unhandled: the element has played before or it would not be reported at all, so this is rare,
        // and an unhandled rejection in a content script is noise in the user's console.
        Promise.resolve(el.play()).catch(() => {});
        break;
      case "pause":
        el.pause();
        break;
      case "toggle":
        if (el.paused) Promise.resolve(el.play()).catch(() => {});
        else el.pause();
        break;
      case "stop":
        el.pause();
        try {
          el.currentTime = 0;
        } catch (e) {}
        break;
      case "seek": {
        const seconds = Number(cmd.value) / 1000;
        if (Number.isFinite(seconds) && seconds >= 0) {
          try {
            el.currentTime = seconds;
          } catch (e) {}
        }
        break;
      }
      case "volume": {
        const v = Math.min(1, Math.max(0, Number(cmd.value)));
        if (Number.isFinite(v)) {
          el.volume = v;
          // Unmuted on the way past, the same choice the daemon's master-volume path makes: moving a
          // slider that changes a number nobody can hear reads as a broken control.
          if (v > 0) el.muted = false;
        }
        break;
      }
    }
    // Immediately, and forced past the deduplication: the phone is holding a slider that needs to be
    // told where it landed.
    clearTimeout(debounce);
    setTimeout(() => send(true), 60);
  }

  // ── the port ──────────────────────────────────────────────────────────────────────────────────

  function connect() {
    try {
      port = api.runtime.connect({ name: "orbit-media" });
    } catch (e) {
      setTimeout(connect, RECONNECT_MS);
      return;
    }
    port.onMessage.addListener(apply);
    port.onDisconnect.addListener(() => {
      port = null;
      // The background page idles out and is restarted on demand in both browsers, so a disconnect is
      // ordinary rather than an error.
      setTimeout(connect, RECONNECT_MS);
    });
    lastSent = "";
    send(false);
  }

  connect();
  // Forced past the deduplication, unlike an event-driven report. A *paused* tab's report is byte-for-byte
  // identical every time, so a deduplicated heartbeat sends nothing — and then the background page, which
  // both browsers terminate when idle, is never poked and its own 25s flush timer dies with it. The tab
  // set would then expire at the daemon and a paused tab would lose its per-tab player for no reason.
  //
  // It costs one in-process message per tab per 25s and no network at all: the background page
  // deduplicates the *aggregate* before anything reaches the helper.
  heartbeat = setInterval(() => send(true), HEARTBEAT_MS);
  window.addEventListener("pagehide", () => {
    clearInterval(heartbeat);
    clearTimeout(debounce);
  });
})();
