// Orbit browser extension — the background page.
//
// Two jobs, and nothing else:
//
//  1. Collapse per-frame reports from the content scripts into one report per *tab*, and hand the whole
//     set to the native-messaging helper.
//  2. Take commands back from the helper and post them down the right tab's port.
//
// ## What it deliberately cannot do
//
// This extension has **no host permission for 127.0.0.1**, so it cannot reach Orbit's automation API at
// all — not `/browser/media`, and not `/esp/relay`, which flips a mains relay. The API token is never in
// the browser. Everything goes through `runtime.connectNative`, and the helper on the other end holds
// the token, hardcodes the host and port, and will construct exactly two request paths. See
// `browser/README.md` §Security.
//
// It also has no "tabs" permission. Content scripts open a port to here; `port.sender` identifies the
// tab and frame, commands travel back down the same port, and a port disconnecting *is* the tab closing
// or navigating away — so there is no tab bookkeeping to get out of step with reality.

"use strict";

const api = typeof browser !== "undefined" ? browser : chrome;

/** Matches the name in the native-messaging manifest that `install.sh` writes. */
const HOST_NAME = "dev.orbit.browser";

/**
 * The daemon expires a browser's tab set after 90s (`BROWSER_TTL` in `plugin/deskmedia.rs`). Flushing
 * at least this often proves the extension is alive; it is not how the phone's progress bar moves.
 */
const FLUSH_MS = 25_000;

/** Collapses the burst of frame reports that one play press produces into a single flush. */
const FLUSH_DEBOUNCE_MS = 400;

const RECONNECT_MS = 3_000;

/** `"<tabId>:<frameId>"` -> the last report from that frame. */
const frames = new Map();
/** `"<tabId>:<frameId>"` -> the content-script port for that frame. */
const ports = new Map();
/**
 * tabId -> the frame key whose report won [`collapse`], which is where a command for that tab goes.
 *
 * Keyed by frame and not by tab because a command has to reach the frame holding the element that was
 * *reported*. Sending it to whichever frame connected last would pause an advert iframe and leave the
 * video running, with the phone showing that the pause succeeded.
 */
const chosenFrame = new Map();

let host = null;
let flushTimer = null;
let heartbeat = null;
let lastFlush = "";

/**
 * Hostnames never reported, from `storage.local`.
 *
 * A privacy escape hatch with a real reason to exist: a report carries the page URL so the daemon can
 * derive cover art from it, and some tabs are nobody's business. Set it from the extension's console:
 *
 *     browser.storage.local.set({ ignoreHosts: ["bank.example", "webmail.example"] })
 *
 * Matched on the reported `site`, as a suffix, so one entry covers subdomains.
 */
let ignoreHosts = [];

function loadIgnoreList() {
  try {
    Promise.resolve(api.storage.local.get("ignoreHosts")).then((v) => {
      ignoreHosts = Array.isArray(v && v.ignoreHosts) ? v.ignoreHosts : [];
    });
  } catch (e) {
    ignoreHosts = [];
  }
}

function ignored(site) {
  if (!site) return false;
  return ignoreHosts.some((h) => site === h || site.endsWith("." + h));
}

/** `firefox` or `chromium`, matching the daemon's `BROWSER_KINDS`. */
function browserKind() {
  // `getBrowserInfo` exists only on Gecko. Feature-detected rather than sniffed from the user agent,
  // which every Chromium fork rewrites.
  return typeof browser !== "undefined" && browser.runtime && browser.runtime.getBrowserInfo
    ? "firefox"
    : "chromium";
}

// ── aggregation ─────────────────────────────────────────────────────────────────────────────────

/**
 * One report per tab, picking the most interesting frame.
 *
 * This exists because a page can play video in an iframe — an embedded player on a news site, most of
 * YouTube's own surfaces at various times — and each frame runs its own content script. Two frames of
 * one tab would otherwise produce two reports with the same `tab_id`, which the daemon refuses outright
 * (see `parse_browser_report`) rather than silently turning into one ambiguous player.
 *
 * Playing beats paused, then longer beats shorter: the main video, not the sidebar preview.
 */
function collapse() {
  const best = new Map();
  chosenFrame.clear();
  for (const [key, tab] of frames) {
    if (!tab) continue;
    if (ignored(tab.site)) continue;
    const tabId = Number(key.split(":")[0]);
    const held = best.get(tabId);
    const better =
      !held ||
      (tab.status === "Playing" && held.status !== "Playing") ||
      (tab.status === held.status && tab.length_us > held.length_us);
    if (better) {
      best.set(tabId, tab);
      chosenFrame.set(tabId, key);
    }
  }
  return [...best.entries()].map(([tabId, tab]) => ({ ...tab, tab_id: tabId }));
}

function scheduleFlush() {
  clearTimeout(flushTimer);
  flushTimer = setTimeout(flush, FLUSH_DEBOUNCE_MS);
}

function flush(force) {
  const tabs = collapse();
  const body = JSON.stringify(tabs);
  // An unchanged heartbeat still goes out, because its other job is to prove liveness to the daemon's
  // 90s expiry — but only on the timer, never on an event. `force` is the timer.
  if (!force && body === lastFlush) return;
  lastFlush = body;
  if (!host) {
    connectHost();
    return;
  }
  try {
    host.postMessage({ type: "media", browser: browserKind(), tabs, active: activeTab });
  } catch (e) {
    lastFlush = "";
    host = null;
    connectHost();
  }
}

// ── the content-script ports ────────────────────────────────────────────────────────────────────

api.runtime.onConnect.addListener((port) => {
  const tab = port.sender && port.sender.tab;
  if (!tab || typeof tab.id !== "number") return;
  const key = `${tab.id}:${port.sender.frameId || 0}`;
  ports.set(key, port);

  port.onMessage.addListener((msg) => {
    if (!msg) return;
    // The focused page. Kept whether or not it has media on it — a page worth sending to a phone is
    // usually an article rather than a video, which is exactly why this is a separate message.
    if (msg.type === "here") {
      if (typeof msg.url === "string" && /^https?:/i.test(msg.url)) {
        activeTab = { url: msg.url, title: msg.title || null };
        scheduleFlush();
      }
      return;
    }
    if (msg.type !== "media") return;
    frames.set(key, msg.tab);
    scheduleFlush();
  });

  port.onDisconnect.addListener(() => {
    frames.delete(key);
    if (ports.get(key) === port) ports.delete(key);
    // Immediately, not on the debounce: a closed tab must stop being offered as a remote at once, and
    // the report that removes it is the whole point of the message.
    scheduleFlush();
  });
});

// ── the native helper ───────────────────────────────────────────────────────────────────────────

function connectHost() {
  if (host) return;
  try {
    host = api.runtime.connectNative(HOST_NAME);
  } catch (e) {
    console.warn("orbit: cannot start the native helper —", e && e.message);
    setTimeout(connectHost, RECONNECT_MS);
    return;
  }
  host.onMessage.addListener((msg) => {
    if (!msg) return;
    if (msg.type === "commands") {
      for (const cmd of msg.commands || []) dispatch(cmd);
      return;
    }
    if (msg.type === "status" && msg.daemon === false) {
      // Logged once per transition by the helper, not per attempt, so this is not a loop of noise.
      console.info("orbit: the daemon is not answering —", msg.error);
    }
    // A `ping` needs no handling. Its purpose is arriving: on Chromium a message from a port resets the
    // service worker's idle timer, so the helper's poll keeps this page alive without a keepalive hack.
  });
  host.onDisconnect.addListener(() => {
    const e = api.runtime.lastError;
    host = null;
    lastFlush = "";
    console.warn("orbit: the native helper stopped —", (e && e.message) || "no reason given");
    setTimeout(connectHost, RECONNECT_MS);
  });
  lastFlush = "";
  flush(true);
}

// ── The one tab Orbit owns ──────────────────────────────────────────────────────────────────────
//
// Search-and-play's "same tab" needs *something* to remember which tab was opened, and the extension
// is the only place that can: it is the only side that sees a tab close. So the daemon queues a
// `navigate` intent with `tab_id: 0` and this decides whether to reuse or create — see the note in
// `daemon/src/plugin/watch.rs`.
//
// Not persisted. A tab id is meaningless across a browser restart, and a stale one would navigate
// whatever tab happened to inherit the number.
let orbitTab = null;

try {
  // The one thing the daemon cannot know. Without this the id survives the tab and the next
  // `navigate` either fails or, worse, lands on a reused id belonging to something else.
  api.tabs.onRemoved.addListener((id) => {
    if (id === orbitTab) {
      console.info("orbit: our tab was closed; the next play will open a new one");
      orbitTab = null;
    }
  });
} catch (e) {
  // No tabs API (a stripped test harness). `navigate` then falls back to creating a tab every time,
  // which is the pre-existing behaviour rather than a failure.
}

/**
 * Is this a URL this extension is willing to be *told* to navigate to?
 *
 * A deliberate second check. The daemon already builds the URL from a validated video id and runs it
 * past its own `safe_to_open`, so this is not distrust of the daemon — it is keeping the extension's
 * authority as narrow as it was before this feature existed. Its README's claim is that the extension
 * holds exactly "report media, collect media commands"; the honest new claim is "…and navigate my own
 * tab to a YouTube watch page", not "navigate anywhere the loopback socket says".
 */
function playableUrl(raw) {
  let u;
  try {
    u = new URL(String(raw));
  } catch (e) {
    return null;
  }
  if (u.protocol !== "https:") return null;
  const host = u.hostname.replace(/^www\./, "");
  if (host !== "youtube.com" && host !== "youtu.be" && host !== "m.youtube.com") return null;
  return u.toString();
}

async function navigate(raw) {
  const url = playableUrl(raw);
  if (!url) {
    console.warn("orbit: refusing to navigate to", raw, "— not a YouTube watch URL");
    return;
  }
  if (orbitTab !== null) {
    try {
      await api.tabs.update(orbitTab, {url, active: true});
      return;
    } catch (e) {
      // The tab is gone and `onRemoved` did not reach us — a browser restart, or a listener that
      // never attached. Fall through and open one rather than dropping the play.
      console.info("orbit: our remembered tab is gone; opening a new one");
      orbitTab = null;
    }
  }
  try {
    const tab = await api.tabs.create({url, active: true});
    orbitTab = tab && typeof tab.id === "number" ? tab.id : null;
  } catch (e) {
    console.warn("orbit: could not open a tab —", (e && e.message) || "no reason given");
  }
}

/**
 * The page the user is looking at, as last reported by a focused content script.
 *
 * `null` until something is focused. Not derived from `tabs.query`, deliberately: that needs the
 * `tabs` permission, which would let this extension read the address of every tab rather than the one
 * in front of the user. A content script reporting its own `location.href` needs no permission at all.
 */
let activeTab = null;

function dispatch(cmd) {
  if (!cmd) return;
  // `navigate` is not addressed to a tab's content script — it *is* the tab decision, so it is
  // handled before the port lookup below, which would find nothing for `tab_id: 0` and drop it.
  if (cmd.action === "navigate") {
    navigate(cmd.text);
    return;
  }
  if (typeof cmd.tab_id !== "number") return;
  const key = chosenFrame.get(cmd.tab_id);
  const port = key && ports.get(key);
  if (!port) {
    // The tab went away between the phone pressing the button and the command arriving. Dropped, and
    // said so: the alternative is applying it to some other tab, which is worse than nothing.
    console.info("orbit: dropping", cmd.action, "for tab", cmd.tab_id, "— no longer connected");
    return;
  }
  try {
    port.postMessage({ action: cmd.action, value: cmd.value });
  } catch (e) {
    ports.delete(key);
  }
}

// ── start ───────────────────────────────────────────────────────────────────────────────────────

loadIgnoreList();
try {
  api.storage.onChanged.addListener(loadIgnoreList);
} catch (e) {}
connectHost();
heartbeat = setInterval(() => flush(true), FLUSH_MS);
