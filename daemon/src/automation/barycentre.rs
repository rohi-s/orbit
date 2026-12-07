//! Barycentre — the laptop's own control page.
//!
//! ## Why a page and not another screen
//!
//! Everything here is already reachable: the phone has screens for it, the Shell popup has a Deck of it,
//! and `orbitctl` has all of it. What none of those can be is *roomy*. A popup that grows past the height
//! of the panel it hangs from is the complaint that produced the Deck rewrite, and a phone screen has one
//! column. The things that keep getting deferred — a scanned-document editor, a per-app notification
//! list, the settings that currently hide behind one collapsed row — are deferred because there is
//! nowhere with space to put them.
//!
//! A browser tab has space, and this daemon already runs an HTTP server.
//!
//! ## Why it is safe to put the API token in the page
//!
//! This is the decision worth reading twice, because getting it wrong would hand relay control to any
//! web page the user visits.
//!
//! * The server **cannot** be reached from the network: `http::serve` refuses outright to bind a
//!   non-loopback address, with a log line saying why. Not a convention — a hard refusal.
//! * The server sends **no `Access-Control-*` header at all**, which `http.rs` records as deliberate. So
//!   a page on any other origin cannot *read* a response from it. It can fire a request blindly, but it
//!   cannot see the reply, and therefore cannot lift the token out of this page.
//! * A custom header like `X-Orbit-Token` forces a CORS **preflight**, and with no CORS approval the
//!   preflight is never answered. So a foreign page cannot even send the header.
//!
//! Which is the whole point of the token: loopback is not a boundary, because the browser is *on*
//! loopback. The token is what stops a random page POSTing to `/esp/relay`. Embedding it in a
//! same-origin page changes none of that — the page and the API share an origin, so the page may read
//! what it likes, and nobody else may read the page.
//!
//! **If anyone ever adds a permissive CORS header to `http.rs`, this reasoning collapses and the token
//! must come out of the page.** That is the one edit that would turn this from safe into a hole.
//!
//! ## Self-contained on purpose
//!
//! One string, no asset files, no install step, no second thing to keep in sync with the binary. It also
//! means the page cannot be stale relative to the daemon serving it, which for a control surface is
//! worth more than the tidiness of separate files.

/// The page, with the token substituted in.
///
/// `token` is written into a JS constant rather than a `<meta>` tag for no deep reason beyond keeping it
/// in one place; either is equally visible to the page and equally invisible to another origin.
pub fn page(token: &str) -> String {
    PAGE.replace("__TOKEN__", token)
}

/// Escape nothing and interpolate nothing but the token.
///
/// Everything else the page shows is fetched by the page itself as JSON and inserted with
/// `textContent`, never `innerHTML` — so a note, a profile name or a strip source that happens to
/// contain markup is text rather than an injection. That rule matters more here than usual, because some
/// of these strings arrive from the *phone*, which is a different device with its own bugs.
const PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Barycentre — Orbit</title>
<style>
:root{
  --bg:#111114; --card:#1a1a1f; --chip:#22222a; --line:rgba(128,128,128,.22);
  --fg:#e8e8ea; --dim:#9a9aa2; --accent:#a78bfa; --ok:#3fb950; --bad:#ff7b72; --warn:#d29922;
}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);
  font:15px/1.5 system-ui,-apple-system,"Segoe UI",sans-serif;padding:22px}
main{max-width:940px;margin:0 auto}
h1{font-size:19px;margin:0;font-weight:650;letter-spacing:.2px}
.top{display:flex;align-items:center;gap:14px;margin-bottom:4px}
.lights{display:flex;gap:6px;margin-left:auto}
.dot{width:10px;height:10px;border-radius:5px;border:1px solid var(--line);background:transparent}
.dot.ok{background:var(--ok);border-color:var(--ok)}
.dot.bad{background:var(--bad);border-color:var(--bad)}
.sub{color:var(--dim);font-size:13px;margin:0 0 20px}
section{background:var(--card);border:1px solid var(--line);border-radius:12px;
  padding:14px 16px;margin-bottom:14px}
h2{font-size:11px;text-transform:uppercase;letter-spacing:.08em;color:var(--dim);
  margin:0 0 10px;font-weight:700}
.row{display:flex;gap:8px;flex-wrap:wrap;margin-bottom:10px}
.row:last-child{margin-bottom:0}
button{font:inherit;font-size:13px;color:var(--fg);background:transparent;
  border:1px solid var(--line);border-radius:8px;padding:8px 13px;cursor:pointer;
  min-width:44px;transition:background .12s,border-color .12s}
button:hover:not(:disabled){background:var(--chip)}
button[aria-pressed="true"]{background:var(--accent);border-color:var(--accent);color:#141418}
button:disabled{opacity:.4;cursor:default}
label.slider{display:flex;align-items:center;gap:12px;width:100%}
input[type=range]{flex:1;accent-color:var(--accent)}
.note{color:var(--dim);font-size:12px;margin-top:10px;min-height:2.6em}
.err{color:var(--bad)}
input[type=time],select{font:inherit;font-size:13px;color:var(--fg);background:var(--chip);
  border:1px solid var(--line);border-radius:8px;padding:7px 10px}
table{width:100%;border-collapse:collapse;font-size:13px}
th{text-align:left;color:var(--dim);font-weight:600;font-size:11px;text-transform:uppercase;
  letter-spacing:.06em;padding:0 8px 6px 0}
td{padding:6px 8px 6px 0;border-top:1px solid var(--line)}
.warn{color:var(--warn)}
input[type=color]{width:54px;height:34px;padding:2px;background:var(--chip);
  border:1px solid var(--line);border-radius:8px;cursor:pointer}
</style>
</head>
<body>
<main>
  <div class="top">
    <h1>Barycentre</h1>
    <div class="lights">
      <span class="dot" id="l-phone" title="Phone"></span>
      <span class="dot" id="l-strip" title="LED strip"></span>
      <span class="dot" id="l-room"  title="Room controller"></span>
    </div>
  </div>
  <p class="sub" id="sub">reading…</p>

  <section>
    <h2>Lights &amp; fan</h2>
    <div class="row" id="relays"></div>
    <h2>Fan speed</h2>
    <div class="row" id="fan"></div>
    <h2>Scenes</h2>
    <div class="row" id="dim"></div>
    <h2>Rooms</h2>
    <div class="row" id="profiles"></div>
  </section>

  <section>
    <h2>LED strip</h2>
    <div class="row" id="sources"></div>
    <label class="slider">
      <span style="color:var(--dim);font-size:12px">Brightness</span>
      <input type="range" id="bri" min="0" max="255" value="0">
    </label>
    <div class="row" style="margin-top:12px;align-items:center">
      <input type="color" id="col" value="#ffaa5a" title="Pick any colour">
      <input type="text" id="pname" placeholder="name this look" maxlength="40"
             style="font:inherit;font-size:13px;color:var(--fg);background:var(--chip);
                    border:1px solid var(--line);border-radius:8px;padding:7px 10px;width:160px">
      <button id="psave">Save</button>
    </div>
    <div class="row" id="presets" style="margin-top:10px"></div>

    <h2 style="margin-top:18px">Keyboard light</h2>
    <div id="keylight"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0">
      Holds the 32 LEDs along the bottom of the monitor — the ones facing the desk — at a fixed warm
      light, whatever else the strip is doing. It is a floor, not a mode: screen following on a dark
      page can no longer take the light off your keyboard, and a bright page keeps its own bottom edge
      because the floor only ever raises a pixel. Switching it on switches the strip on, because the
      node scales realtime frames by its master brightness and an off strip shows nothing. While it is
      on and nothing else is driving the strip, the strip is showing this and only this — the node's own
      effects cannot run underneath it.
    </p>
  </section>

  <section>
    <h2>Schedules <span id="clock" style="text-transform:none;letter-spacing:0;font-weight:400"></span></h2>
    <div id="sched"></div>
    <details style="margin-top:12px">
      <summary style="cursor:pointer;color:var(--dim);font-size:13px">Add a schedule</summary>
      <div class="row" style="margin-top:10px;align-items:center">
        <input type="time" id="s-time" value="07:30">
        <span id="s-days" class="row" style="margin:0"></span>
      </div>
      <div class="row" style="align-items:center">
        <select id="s-act"></select>
        <label style="color:var(--dim);font-size:12px;display:flex;gap:6px;align-items:center">
          <input type="checkbox" id="s-once"> once only
        </label>
        <button id="s-save">Save</button>
      </div>
    </details>
  </section>

  <section>
    <h2>This phone</h2>
    <div id="phone"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0" id="phonenote"></p>
  </section>

  <section>
    <h2>Phone shortcuts</h2>
    <div id="shorts"></div>
    <div class="row" style="margin-top:10px">
      <button id="shortsave">Publish to the phone</button>
    </div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0" id="shortnote"></p>
  </section>

  <section>
    <h2>Which apps reach this desktop</h2>
    <div id="apps"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0">
      Every app this laptop has actually received a notification from. Excluding one keeps it in the
      phone's shade and out of the desktop's. Media notifications are always withheld regardless —
      dismissing one stops the phone's player.
    </p>
  </section>

  <section>
    <h2>Voice <span id="vstate" style="text-transform:none;letter-spacing:0;font-weight:400;
        color:var(--dim);font-size:12px"></span></h2>
    <div id="voice"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0" id="vnote"></p>
    <details style="margin-top:12px">
      <summary>What it heard recently</summary>
      <div id="vhist" style="margin-top:10px"></div>
      <div class="row" style="margin-top:10px">
        <button id="vclear">Forget the history</button>
      </div>
      <p style="color:var(--dim);font-size:11.5px;margin:8px 0 0">
        Transcripts only, capped at 200 and oldest-first — kept so a misheard phrase can be fixed
        against what was actually said. The recording itself is deleted the moment it is transcribed
        and is never stored.
      </p>
    </details>
  </section>

  <section>
    <h2>Phone's sound here</h2>
    <div id="bta"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0">
      Bluetooth hands-free: the phone's own audio routing, so <em>calls</em> come through too. An app
      cannot do this — Android forbids third-party call-audio capture — which is why this is a
      Bluetooth link rather than another Orbit stream. Pairing itself stays in Bluetooth settings,
      because it needs a confirmation on both screens.
    </p>
  </section>

  <section>
    <h2>Strip calibration <span id="calid" style="text-transform:none;letter-spacing:0;
        font-weight:400;color:var(--dim);font-size:12px"></span></h2>
    <div id="cal"></div>
    <div class="row" style="margin-top:12px;align-items:center">
      <button id="calreset">Back to no correction</button>
    </div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0">
      An LED strip is not a calibrated screen — its red is usually strong and its white has a cast, and
      only corrected numbers fix that. Applies to everything this laptop streams: static colour, both
      music modes and screen following. Effects that run on the ESP itself are not affected.
    </p>
  </section>

  <section>
    <h2>Keyboard shortcuts</h2>
    <div class="row" style="align-items:center">
      <select id="sc-action" style="font:inherit;font-size:13px;color:var(--fg);background:var(--chip);
              border:1px solid var(--line);border-radius:8px;padding:7px 10px"></select>
      <input type="text" id="sc-key" placeholder="&lt;Super&gt;&lt;Shift&gt;l" maxlength="60"
             style="font:inherit;font-size:13px;color:var(--fg);background:var(--chip);
                    border:1px solid var(--line);border-radius:8px;padding:7px 10px;width:170px">
      <button id="sc-save">Bind</button>
    </div>
    <div id="sc-list" style="margin-top:12px"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0" id="sc-note"></p>
  </section>

  <section>
    <h2>This desktop</h2>
    <div id="prefs"></div>
    <p style="color:var(--dim);font-size:12px;margin:10px 0 0" id="prefsnote"></p>
    <details style="margin-top:12px">
      <summary>Known limitations</summary>
      <ul id="limits" style="margin:10px 0 0;padding-left:18px;color:var(--dim);font-size:13px;
                             line-height:1.5"></ul>
    </details>
  </section>

  <p class="note" id="msg"></p>
</main>
<script>
const TOKEN = "__TOKEN__";

// Reads are public routes; writes carry the token. Kept as two helpers so a write can never be sent
// without it by accident.
async function get(path){
  const r = await fetch(path, {cache:"no-store"});
  if(!r.ok) throw new Error(path + " -> " + r.status);
  return r.json();
}
async function post(path){
  const r = await fetch(path, {method:"POST", headers:{"X-Orbit-Token":TOKEN}});
  let body = null;
  try { body = await r.json(); } catch(e) {}
  if(!r.ok) throw new Error((body && body.error) || (path + " -> " + r.status));
  return body;
}

const msg = document.getElementById("msg");
function say(text, bad){
  msg.textContent = text || "";
  msg.className = "note" + (bad ? " err" : "");
}

// `textContent`, never innerHTML — see the module note in barycentre.rs. Some of these strings come
// from the phone.
function chip(label, pressed, onClick, disabled, localOnly){
  const b = document.createElement("button");
  b.textContent = label;
  if(pressed) b.setAttribute("aria-pressed","true");
  if(disabled) b.disabled = true;
  b.addEventListener("click", async () => {
    try {
      await onClick();
      say("");
      // `localOnly` is for controls that change nothing on any device — the weekday chips on an
      // unsaved schedule. Refreshing would redraw them from the ESP and undo the click, which looks
      // exactly like a button that does not work.
      if(!localOnly) await refresh();
    }
    catch(e){ say(String(e.message || e), true); }
  });
  return b;
}
// The phone's own report of itself, taken at handshake and shown verbatim.
//
// This is the half of the phone's Settings screen that can honestly live on the laptop: what the
// device is, and which permissions Orbit actually holds on it. The other half — *granting* one — is
// not here and cannot be, because Android does not let one device grant a permission on another.
// So this reports and names; the last tap stays on the phone. Saying so plainly beats a button that
// looks like it would work and does not.
const GRANT_LABELS = {
  notification_listener: "Read the phone's notifications",
  notification_sync:     "Mirror notifications to this desktop",
  media_sessions:        "See and control what is playing",
  file_receive:          "Receive files",
  post_notifications:    "Show its own notifications",
};

// Which Orbit actions the phone offers to Samsung Routines.
//
// The catalogue comes from the phone, never from a copy kept here: only the installed app knows which
// actions its own build can perform, and a list duplicated on this side would drift the first time
// either end shipped alone.
//
// Order matters and is preserved — it is the only control over how the entries appear in the Routines
// picker — so this keeps a chosen array rather than reading checkbox order off the DOM.
let SHORT_CHOSEN = null;

function renderShortcuts(s){
  const note = document.getElementById("shortnote");
  const save = document.getElementById("shortsave");
  if (!s || !s.seen) {
    fill("shorts", []);
    // "Never answered" and "publishes nothing" are different states and only one is a problem.
    note.textContent = s ? "The phone has not reported its shortcuts yet." : "The daemon is not answering.";
    save.disabled = true;
    return;
  }
  save.disabled = false;
  if (SHORT_CHOSEN === null) SHORT_CHOSEN = (s.published || []).slice();

  const max = s.max || 15;
  const nodes = (s.catalogue || []).map(a => {
    const on = SHORT_CHOSEN.includes(a.id);
    const row = document.createElement("div");
    row.style.cssText = "display:flex;align-items:center;gap:8px;padding:3px 0";
    const b = chip(a.label, on, () => {
      const at = SHORT_CHOSEN.indexOf(a.id);
      if (at >= 0) {
        SHORT_CHOSEN.splice(at, 1);
      } else {
        // Appended, so the order is the order you picked them in — which is the order they appear in
        // the routine builder.
        if (SHORT_CHOSEN.length >= max) {
          say(`the phone will only publish ${max}`, true);
          return;
        }
        SHORT_CHOSEN.push(a.id);
      }
      renderShortcuts(s);
    });
    row.append(b);
    if (a.needs_laptop) {
      const warn = document.createElement("span");
      // Worth saying on the row rather than in a footnote: a routine is most likely to fire while the
      // laptop is asleep, and these are the ones that will quietly do nothing when it is.
      warn.textContent = "needs the laptop awake";
      warn.style.cssText = "color:var(--dim);font-size:11.5px";
      row.append(warn);
    }
    return row;
  });
  fill("shorts", nodes);
  note.textContent = `${SHORT_CHOSEN.length} of ${max} chosen. They appear in Samsung Routines under ` +
    `"Open an app or do an app action", and in the launcher when you long-press Orbit.`;
}

function renderPhone(p){
  const note = document.getElementById("phonenote");
  if (!p || p.seen !== true) {
    fill("phone", []);
    // A phone that has never connected is an ordinary state, not a fault — and an empty grant
    // list would otherwise read as "everything is denied", a different and alarming claim.
    note.textContent = p ? "No phone has connected yet." : "The daemon is not answering.";
    return;
  }
  const c = p.capabilities || {};
  const d = c.device || {};
  const nodes = [];

  const head = document.createElement("div");
  head.style.cssText = "margin-bottom:10px";
  const name = document.createElement("div");
  name.textContent = p.device_name || d.model || "phone";
  name.style.cssText = "font-weight:600";
  const spec = document.createElement("div");
  const bits = [];
  if (d.manufacturer || d.model) bits.push([d.manufacturer, d.model].filter(Boolean).join(" "));
  if (d.android_release) bits.push("Android " + d.android_release +
      (d.sdk_int ? " (API " + d.sdk_int + ")" : ""));
  if (d.soc && d.soc !== "unknown") bits.push(d.soc);
  if ((p.plugins || []).length) bits.push(p.plugins.length + " plugins");
  spec.textContent = bits.join("  ·  ");
  spec.style.cssText = "color:var(--dim);font-size:12px";
  head.append(name, spec);
  nodes.push(head);

  const grants = c.grants || {};
  const keys = Object.keys(grants).sort();
  for (const k of keys) {
    const row = document.createElement("div");
    row.style.cssText = "display:flex;align-items:center;gap:8px;padding:3px 0";
    const dot = document.createElement("span");
    dot.className = "dot" + (grants[k] ? " ok" : " bad");
    const label = document.createElement("span");
    // Falls back to the raw key rather than hiding an unknown grant: one this page has no label
    // for is still a fact about the phone, and naming it later is cheaper than wondering why it
    // never appeared at all.
    label.textContent = GRANT_LABELS[k] || k;
    if (!grants[k]) label.style.color = "var(--dim)";
    row.append(dot, label);
    nodes.push(row);
  }
  fill("phone", nodes);

  const denied = keys.filter(k => !grants[k]).length;
  note.textContent = denied
    ? denied + " not granted. Only the phone can grant them — open Orbit there, where each one "
      + "names the exact screen to go to."
    : "Everything Orbit asks for is granted. Reported by the phone itself when it last connected.";
}

function fill(id, nodes){
  const el = document.getElementById(id);
  el.replaceChildren(...nodes);
}
function light(id, state){
  const el = document.getElementById(id);
  el.className = "dot" + (state === true ? " ok" : state === false ? " bad" : "");
  el.title = el.title.split(" —")[0] + " — " +
    (state === true ? "reachable" : state === false ? "not answering" : "unknown");
}

const RELAYS = [[1,"Main light"],[2,"Night light"],[3,"Fan power"]];
const DIM = [[0,"Dim all"],[1,"Dim lights"],[2,"Undim"]];
const SRC_LABEL = {"off":"Off","static":"Static","music-perimeter":"Music",
                   "music-edge":"Edges","screen":"Screen"};

let briBusy = 0;
document.getElementById("bri").addEventListener("change", async (e) => {
  // On `change`, not `input`: every intermediate value would be an HTTP POST to a device whose web
  // server is already contended by the pixel stream. The phone's strip bars follow the same rule.
  briBusy = Date.now();
  try { await post("/light/brightness?bri=" + e.target.value); say(""); }
  catch(err){ say(String(err.message || err), true); }
});

async function refresh(){
  // Settled individually: one unreachable device must not blank the whole page, which is the same rule
  // the phone's screens follow. `allSettled`, never `all`.
  const [status, esp, srcs, lightSt, profs, phone, shorts] = await Promise.allSettled([
    get("/status"), get("/esp/state"), get("/light/sources"), get("/light"), get("/profiles"),
    get("/phone"), get("/phone/shortcuts"),
  ]);

  const st = status.status === "fulfilled" ? status.value : null;
  const peer = st && st.peers && st.peers.length ? st.peers[0] : null;
  document.getElementById("sub").textContent = st
    ? ("orbitd " + (st.version || "?") + (peer ? "  ·  " + (peer.name || peer) : "  ·  no device"))
    : "the daemon is not answering";
  light("l-phone", st ? !!(st.peers && st.peers.length) : null);

  renderPhone(phone.status === "fulfilled" ? phone.value : null);
  renderShortcuts(shorts.status === "fulfilled" ? shorts.value : null);

  const e = esp.status === "fulfilled" ? esp.value : null;
  const reachable = !!(e && e.available !== false);
  light("l-room", e ? reachable : null);

  const relays = (e && e.relays) || {};
  fill("relays", RELAYS.map(([n,label]) => {
    const on = !!relays[String(n)];
    // Absolute, never a toggle: this page draws a known state, and a command whose meaning depends on
    // what the device believes would invert after anyone uses the wall switch.
    return chip(label, on, () => post("/esp/relay/set?relay="+n+"&on="+(on?"false":"true")), !reachable);
  }));
  const fan = e && Number.isInteger(e.fan_speed) ? e.fan_speed : null;
  fill("fan", [0,1,2,3,4].map(s =>
    chip(s === 0 ? "Off" : String(s), s === fan, () => post("/esp/fan?speed="+s), !reachable)));
  fill("dim", DIM.map(([m,label]) => chip(label, false, () => post("/esp/dim?mode="+m), !reachable)));

  const p = profs.status === "fulfilled" ? profs.value : null;
  const list = (p && p.profiles) || [];
  fill("profiles", list.length
    ? list.map(x => chip(x.name, x.name === p.active, () => post("/profile?name="+encodeURIComponent(x.name))))
    : [Object.assign(document.createElement("span"),
        {textContent:"none defined", style:"color:var(--dim);font-size:13px"})]);

  const sd = srcs.status === "fulfilled" ? srcs.value : null;
  const driving = sd && sd.source;
  fill("sources", (sd && sd.sources ? sd.sources : []).map(s =>
    chip(SRC_LABEL[s.id] || s.id, s.id === driving,
         () => post("/light/source?source=" + encodeURIComponent(s.id)),
         s.available === false)));

  const ls = lightSt.status === "fulfilled" ? lightSt.value : null;
  // `answered`, not `reachable`: reachable means frames can be *sent*, which is true of any address
  // that resolves. See GOTCHAS.
  light("l-strip", ls && ls.wled ? !!ls.wled.answered : null);
  await refreshSchedules();
  await refreshApps();
  await refreshPresets();
  await refreshVoice();
  await refreshBtAudio();
  await refreshCalibration();
  await refreshKeylight();
  await refreshShortcuts();
  await refreshPrefs();
  await refreshLimits();

  const bri = ls && ls.wled && typeof ls.wled.brightness === "number" ? ls.wled.brightness : null;
  // Not while a drag is settling, or the slider fights the poll.
  if(bri !== null && Date.now() - briBusy > 1500) document.getElementById("bri").value = bri;
}

// ── Schedules ───────────────────────────────────────────────────────────────
//
// The ten slots live on the ESP, not here, and that is the point: they fire with this laptop off. So the
// page is a view onto the device's EEPROM rather than a store of its own.
const DAYS = [["Mon",1],["Tue",2],["Wed",4],["Thu",8],["Fri",16],["Sat",32],["Sun",64]];

// The firmware's own action vocabulary, from `runAction` in NODEMCU_v1.6.ino. Ids are load-bearing:
// 0-14 are wired to specific relays, dim modes and fan speeds and cannot be renumbered without
// invalidating every schedule already in EEPROM. 15-26 are the AC buttons, left out entirely while the
// IR LED is broken — offering twelve buttons that cannot work is worse than offering none.
const ACTIONS = [
  [1,"Main light on"],[5,"Main light off"],
  [2,"Night light on"],[6,"Night light off"],
  [3,"Fan power on"],[7,"Fan power off"],
  [10,"Fan speed off"],[11,"Fan speed 1"],[12,"Fan speed 2"],[13,"Fan speed 3"],[14,"Fan speed 4"],
  [4,"Dim all"],[8,"Dim lights"],[9,"Undim"],
  [0,"Wake the laptop"],
];
const ACTION_NAME = Object.fromEntries(ACTIONS);

let dayMask = 62;   // Mon-Fri, the common case
function drawDayChips(){
  fill("s-days", DAYS.map(([label,bit]) =>
    chip(label, (dayMask & bit) !== 0, () => { dayMask ^= bit; drawDayChips(); },
         false, /* localOnly */ true)));
}
function maskWords(d){
  if(d === 127) return "every day";
  if(d === 62) return "weekdays";
  if(d === 65) return "weekends";
  return DAYS.filter(([,b]) => d & b).map(([n]) => n).join(" ") || "never";
}

document.getElementById("s-act").replaceChildren(...ACTIONS.map(([id,label]) => {
  const o = document.createElement("option");
  o.value = String(id); o.textContent = label; return o;
}));
drawDayChips();

document.getElementById("s-save").addEventListener("click", async () => {
  const [h,m] = document.getElementById("s-time").value.split(":");
  const act = document.getElementById("s-act").value;
  const once = document.getElementById("s-once").checked ? 1 : 0;
  try{
    const free = await firstFreeSlot();
    if(free === null){ say("all ten slots are full — clear one first", true); return; }
    await post(`/esp/alarms/set?slot=${free}&h=${+h}&m=${+m}&d=${dayMask}&a=${act}&ot=${once}&en=1`);
    say("");
    await refresh();
  }catch(e){ say(String(e.message || e), true); }
});

async function firstFreeSlot(){
  const list = await get("/esp/alarms");
  const slots = Array.isArray(list) ? list : (list.alarms || []);
  for(const a of slots) if(!a.en) return a.id;
  return null;
}

async function refreshSchedules(){
  const [clk, list] = await Promise.allSettled([get("/esp/clock"), get("/esp/alarms")]);
  const c = clk.status === "fulfilled" ? clk.value : null;
  const el = document.getElementById("clock");
  if(c && c.synced === false){
    // The honest warning. Alarms are frozen until NTP locks, so a list that looks armed is a lie.
    el.textContent = "  — the device clock is not set, so nothing will fire";
    el.className = "warn";
  } else if(c && c.time){
    el.textContent = "  — device time " + c.time;
    el.className = "";
  } else {
    el.textContent = "";
  }

  const raw = list.status === "fulfilled" ? list.value : null;
  const slots = Array.isArray(raw) ? raw : (raw && raw.alarms) || [];
  const live = slots.filter(a => a.en);
  const host = document.getElementById("sched");
  if(!live.length){
    const p = document.createElement("p");
    p.style.cssText = "color:var(--dim);font-size:13px;margin:0";
    p.textContent = raw ? "No schedules set. Ten slots are available." : "the room controller is not answering";
    host.replaceChildren(p);
    return;
  }
  const table = document.createElement("table");
  const head = document.createElement("tr");
  for(const h of ["When","Days","Does","",""]){
    const th = document.createElement("th"); th.textContent = h; head.appendChild(th);
  }
  table.appendChild(head);
  for(const a of live){
    const tr = document.createElement("tr");
    const cells = [
      String(a.h).padStart(2,"0") + ":" + String(a.m).padStart(2,"0"),
      maskWords(a.d) + (a.ot ? " (once)" : ""),
      (a.a || []).map(x => ACTION_NAME[x] || ("action " + x)).join(", "),
    ];
    for(const text of cells){
      const td = document.createElement("td"); td.textContent = text; tr.appendChild(td);
    }
    const td = document.createElement("td");
    td.appendChild(chip("Clear", false, () => post("/esp/alarms/clear?slot=" + a.id)));
    tr.appendChild(td);
    table.appendChild(tr);
  }
  host.replaceChildren(table);
}

// ── Colour, continuously ────────────────────────────────────────────────────
//
// A native `<input type=color>` rather than a hand-drawn wheel. The complaint that started this was
// *"still twelve hardcoded swatches"*, and the platform's own picker is genuinely continuous, keyboard
// reachable, remembers recent choices and costs one element. A canvas wheel would be more code and worse
// at all three.
//
// Applying a colour while a stream is live is handled on the daemon side — it takes the strip first, and
// says so — because a colour written underneath 20 frames a second is invisible. See `/light/presets/apply`.
let colBusy = 0;
document.getElementById("col").addEventListener("input", async (e) => {
  // `input`, so the strip follows the picker while it is open — but throttled, because this device's web
  // server is single-core and a drag would otherwise queue dozens of POSTs behind each other.
  const now = Date.now();
  if(now - colBusy < 120) return;
  colBusy = now;
  const hex = e.target.value;
  const [r,g,b] = [1,3,5].map(i => parseInt(hex.slice(i,i+2),16));
  try{ await post(`/light/color?r=${r}&g=${g}&b=${b}`); say(""); }
  catch(err){ say(String(err.message || err), true); }
});

document.getElementById("shortsave").addEventListener("click", async () => {
  if (!SHORT_CHOSEN) return;
  try{
    await post(`/phone/shortcuts?ids=${encodeURIComponent(SHORT_CHOSEN.join(","))}`);
    say("");
    // Cleared so the next refresh re-reads what the phone *actually* published, rather than showing
    // what was asked for. If the phone clamped or dropped one, the picker should say so.
    SHORT_CHOSEN = null;
    await refresh();
  }catch(e){ say(String(e.message || e), true); }
});

document.getElementById("psave").addEventListener("click", async () => {
  const name = document.getElementById("pname").value.trim();
  if(!name){ say("give the look a name first", true); return; }
  const hex = document.getElementById("col").value;
  const [r,g,b] = [1,3,5].map(i => parseInt(hex.slice(i,i+2),16));
  const bri = document.getElementById("bri").value;
  try{
    await post(`/light/presets/save?name=${encodeURIComponent(name)}&r=${r}&g=${g}&b=${b}&bri=${bri}`);
    document.getElementById("pname").value = "";
    say("");
    await refresh();
  }catch(e){ say(String(e.message || e), true); }
});

async function refreshPresets(){
  const got = await Promise.allSettled([get("/light/presets")]);
  const list = got[0].status === "fulfilled" ? (got[0].value.presets || []) : [];
  const nodes = [];
  for(const p of list){
    // The swatch is the button, so a saved look is recognisable without reading its name — which is the
    // whole reason to save one.
    const b = chip(p.name, false, () => post("/light/presets/apply?name=" + encodeURIComponent(p.name)));
    if(typeof p.r === "number"){
      b.style.borderLeft = "10px solid rgb(" + p.r + "," + p.g + "," + p.b + ")";
    }
    nodes.push(b);
    const x = chip("×", false, () => post("/light/presets/delete?name=" + encodeURIComponent(p.name)));
    x.title = "Delete " + p.name;
    x.style.minWidth = "28px";
    x.style.opacity = ".6";
    nodes.push(x);
  }
  if(!nodes.length){
    const sp = document.createElement("span");
    sp.style.cssText = "color:var(--dim);font-size:13px";
    sp.textContent = "No saved looks yet — pick a colour, name it, Save.";
    nodes.push(sp);
  }
  fill("presets", nodes);
}

// ── Voice ───────────────────────────────────────────────────────────────────
//
// The switches worth reaching without a terminal: whether it listens, whether it answers out loud, and
// where the answer comes out. The wake-word list is here too because several can be loaded at once.
async function refreshVoice(){
  let d;
  try { d = await get("/voice"); }
  catch(e){ fill("voice", [note("Voice is not reachable.")]); return; }
  const w = d.wake || {}, sp = d.speak || {};
  document.getElementById("vstate").textContent =
    w.muted ? "microphone muted" :
    w.listening ? "listening" :
    w.enabled ? "on, starting" : "off";
  document.getElementById("vnote").textContent = w.reason || "";

  const rows = [];
  const toggle = (label, on, path, hint) => {
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:center;gap:12px;padding:6px 0;border-bottom:1px solid var(--line)";
    const left = document.createElement("div");
    left.style.flex = "1";
    const n = document.createElement("div");
    n.textContent = label; n.style.cssText = "font-size:13px";
    left.append(n);
    if(hint){
      const h = document.createElement("div");
      h.textContent = hint;
      h.style.cssText = "color:var(--dim);font-size:11.5px;margin-top:2px;max-width:46ch";
      left.append(h);
    }
    row.append(left, chip(on ? "On" : "Off", on, () => post(path(!on))));
    rows.push(row);
  };

  toggle("Listen for the wake word", !!w.enabled,
    v => `/voice/wake?enabled=${v}`,
    "Off means the microphone is never read at all.");
  toggle("Microphone muted", !!w.muted,
    v => `/voice/mute?muted=${v}`,
    "A hard mute — it stops the capture process, it does not just discard what it hears.");
  toggle("Answer out loud", !!sp.enabled,
    v => `/voice/speak?enabled=${v}`,
    "Spoken replies, through Piper.");
  toggle("Quieten other audio while answering", !!sp.duck,
    v => `/voice/speak?duck=${v}`,
    "Turns the streams that are already playing down, rather than talking over them.");
  toggle("Always answer on the speakers", !!sp.speakers,
    v => `/voice/speak?speakers=${v}`,
    "Answer into the room even when a Bluetooth headset is connected. Off follows whatever this laptop's default output is.");

  // The wake words, as chips. Several can be loaded at once; tapping one removes it, and the field
  // adds one. `hey_orbit` is not a prebuilt model — it needs training — so it is not offered here.
  const wr = document.createElement("div");
  wr.className = "row";
  wr.style.cssText = "align-items:center;gap:8px;padding:10px 0 2px;flex-wrap:wrap";
  const wl = document.createElement("div");
  wl.textContent = "Wake words";
  wl.style.cssText = "font-size:13px;width:150px;flex:none";
  wr.append(wl);
  for(const word of (w.words || [])){
    const c = chip(word + "  ×", false, () => {
      const left = (w.words || []).filter(x => x !== word);
      if(!left.length){ say("keep at least one wake word, or nothing can start it", true); return Promise.resolve(); }
      return post("/voice/wake?words=" + encodeURIComponent(left.join(",")));
    });
    c.title = "Remove " + word;
    wr.append(c);
  }
  for(const cand of ["hey_jarvis","alexa","hey_mycroft","hey_marvin"]){
    if((w.words || []).includes(cand)) continue;
    const c = chip("+ " + cand, false,
      () => post("/voice/wake?words=" + encodeURIComponent([...(w.words||[]), cand].join(","))));
    c.style.opacity = ".65";
    wr.append(c);
  }
  rows.push(wr);

  // Which microphone. A named source rather than only "the node" or "the default", because an external
  // microphone on the desk is the obvious upgrade over one across the room facing a wall — and picking
  // it here avoids changing the *system* default, which would move every other recording on the machine.
  let mics = {mics: [], using: ""};
  try { mics = await get("/voice/mics"); } catch(e){}
  const mr = document.createElement("div");
  mr.className = "row";
  mr.style.cssText = "align-items:center;gap:8px;padding:10px 0 2px;flex-wrap:wrap";
  const ml = document.createElement("div");
  ml.textContent = "Microphone";
  ml.style.cssText = "font-size:13px;width:150px;flex:none";
  mr.append(ml);
  for(const m of (mics.mics || [])){
    mr.append(chip(m.label, m.id === mics.using,
      () => post("/voice/mic?id=" + encodeURIComponent(m.id))));
  }
  rows.push(mr);
  if(mics.note){
    const n = document.createElement("div");
    n.textContent = mics.note;
    n.style.cssText = "color:var(--dim);font-size:11.5px;padding:4px 0 0;max-width:62ch";
    rows.push(n);
  }

  fill("voice", rows);
  await refreshVoiceHistory();
}

async function refreshVoiceHistory(){
  let h = [];
  try { h = (await get("/voice/history")).history || []; } catch(e){}
  if(!h.length){ fill("vhist", [note("Nothing said yet.")]); return; }
  const nodes = [];
  for(const e of h.slice(0, 40)){
    const row = document.createElement("div");
    row.style.cssText = "display:flex;gap:10px;align-items:baseline;padding:5px 0;" +
                        "border-bottom:1px solid var(--line);font-size:12.5px";
    const when = document.createElement("code");
    when.textContent = new Date(e.at * 1000).toLocaleTimeString();
    when.style.cssText = "color:var(--dim);font-size:11px;flex:none;width:74px";
    const said = document.createElement("div");
    said.textContent = e.heard || "(nothing)";
    said.style.flex = "1";
    const got = document.createElement("code");
    got.textContent = e.intent || (e.acted ? "?" : "—");
    got.style.cssText = "font-size:11px;flex:none;color:" + (e.acted ? "var(--ok)" : "var(--dim)");
    const eng = document.createElement("code");
    eng.textContent = e.engine || "";
    eng.style.cssText = "font-size:10.5px;color:var(--dim);flex:none;width:56px;text-align:right";
    row.append(when, said, got, eng);
    nodes.push(row);
  }
  fill("vhist", nodes);
}

document.getElementById("vclear").addEventListener("click", async () => {
  try{ await post("/voice/history/clear"); await refreshVoiceHistory(); say(""); }
  catch(e){ say(String(e.message || e), true); }
});

// ── The phone's audio, over Bluetooth ───────────────────────────────────────
//
// One button and a sentence. The sentence is the important half: every false here has a cause the user
// can act on — Bluetooth off on this laptop, nothing paired, the phone out of range, or a card sitting
// in its `off` profile — and each needs a different action.
async function refreshBtAudio(){
  let d;
  try { d = await get("/btaudio"); }
  catch(e){ fill("bta", [note("Bluetooth status is not readable.")]); return; }

  const nodes = [];
  const head = document.createElement("div");
  head.className = "row";
  head.style.cssText = "align-items:center;gap:12px";

  const dot = document.createElement("span");
  dot.className = "dot" + (d.connected ? " ok" : d.paired ? "" : " bad");
  head.append(dot);

  const label = document.createElement("div");
  label.style.cssText = "font-size:13px;flex:1";
  label.textContent = d.name
    ? (d.connected ? d.name + " — connected" : d.name)
    : "no phone paired as a hands-free gateway";
  head.append(label);

  // Absolute, never a toggle: the button says what it will do, and it is only offered when there is
  // something to pair with. Same rule as the relays — a control that draws a known state uses
  // `on`/`off`, not `flip`.
  if(d.paired){
    head.append(chip(d.connected ? "Disconnect" : "Connect", d.connected,
      () => post(d.connected ? "/btaudio/disconnect" : "/btaudio/connect")));
  }
  nodes.push(head);

  if(d.card){
    const c = document.createElement("div");
    c.style.cssText = "color:var(--dim);font-size:11.5px;margin-top:6px";
    // The profile is shown because `connected` alone does not mean sound arrives — a card in `off`
    // reads as connected over D-Bus and carries nothing.
    c.textContent = "audio card " + d.card + " · profile " + (d.profile || "unknown");
    nodes.push(c);
  }
  if(d.reason){
    const r = document.createElement("div");
    r.style.cssText = "color:var(--warn);font-size:12px;margin-top:6px";
    r.textContent = d.reason;
    nodes.push(r);
  }
  fill("bta", nodes);
}

// ── Strip calibration ───────────────────────────────────────────────────────
//
// Every control here writes one query parameter, and the daemon merges it into what is already stored —
// so a slider does not have to know or resend the other eight settings. That matters more than it looks:
// a page that POSTed the whole object would silently revert anything changed from `orbitctl` or the
// phone between the page loading and the slider moving.
const CAL_ROWS = [
  {key:"white_r", label:"Red ceiling",   min:0, max:255, get:c=>c.white[0]},
  {key:"white_g", label:"Green ceiling", min:0, max:255, get:c=>c.white[1]},
  {key:"white_b", label:"Blue ceiling",  min:0, max:255, get:c=>c.white[2]},
  {key:"saturation", label:"Saturation", min:0, max:2, step:0.05, get:c=>c.saturation_gain},
  {key:"luminance", label:"Brightness",  min:0, max:2, step:0.05, get:c=>c.luminance_gain},
  {key:"floor",   label:"Never darker than", min:0, max:0.2, step:0.002,
   get:c=>c.backlight_threshold},
];

async function refreshCalibration(){
  let d;
  try { d = await get("/light/calibration"); }
  catch(e){ fill("cal", [note("Calibration is not readable.")]); return; }
  const c = d.calibration || {};
  document.getElementById("calid").textContent = d.identity ? "no correction applied" : "active";

  const nodes = [];
  for(const r of CAL_ROWS){
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:center;gap:12px;padding:6px 0";
    const name = document.createElement("div");
    name.textContent = r.label;
    name.style.cssText = "font-size:13px;width:150px;flex:none";
    const inp = document.createElement("input");
    inp.type = "range";
    inp.min = r.min; inp.max = r.max; inp.step = r.step || 1;
    inp.value = r.get(c);
    inp.style.flex = "1";
    const val = document.createElement("code");
    val.textContent = inp.value;
    val.style.cssText = "font-size:11.5px;color:var(--dim);width:52px;text-align:right;flex:none";
    // `input` updates the readout so the drag has a number to follow; only `change` writes, because
    // the strip is a shared device and a drag would otherwise send fifty settings-file writes.
    inp.addEventListener("input", () => { val.textContent = inp.value; });
    inp.addEventListener("change", async () => {
      try{ await post(`/light/calibration?${r.key}=${encodeURIComponent(inp.value)}`); say("");
           await refreshCalibration(); }
      catch(e){ say(String(e.message || e), true); await refreshCalibration(); }
    });
    row.append(name, inp, val);
    nodes.push(row);
  }

  // Colour temperature, as chips rather than a slider: it is a small set of named choices, and the
  // one that matters most ("disabled") is not a position on a scale.
  const temps = document.createElement("div");
  temps.className = "row";
  temps.style.cssText = "align-items:center;gap:8px;padding:8px 0 2px";
  const tl = document.createElement("div");
  tl.textContent = "White point";
  tl.style.cssText = "font-size:13px;width:150px;flex:none";
  temps.append(tl);
  for(const t of (d.temperatures || [])){
    if(t === "custom") continue;   // the per-channel form; the three ceilings above cover that need
    temps.append(chip(t, c.temperature === t,
      () => post("/light/calibration?temperature=" + encodeURIComponent(t)), false, false));
  }
  nodes.push(temps);

  for(const [key, label, on] of [
    ["anti_flicker", "Steady output (stops one-count shimmer)", !!c.anti_flicker],
    ["floor_colored", "Keep the hue at the darkness floor", !!c.backlight_colored],
  ]){
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:center;gap:12px;padding:6px 0";
    const name = document.createElement("div");
    name.textContent = label;
    name.style.cssText = "font-size:13px;flex:1";
    row.append(name, chip(on ? "On" : "Off", on,
      () => post(`/light/calibration?${key}=${on ? "false" : "true"}`)));
    nodes.push(row);
  }
  fill("cal", nodes);
}

document.getElementById("calreset").addEventListener("click", async () => {
  try{ await post("/light/calibration/reset"); say(""); await refreshCalibration(); }
  catch(e){ say(String(e.message || e), true); }
});

// ── The keyboard light ──────────────────────────────────────────────────────
//
// One switch and two sliders, drawn from the daemon rather than from a local variable, so a change made
// from a key binding or `orbitctl` is visible here on the next poll. Same merge-one-parameter rule as
// the calibration section: each control writes only its own value.
//
// The switch is absolute — it posts `on=true` or `on=false`, never a flip — because a control that draws
// a known state must be absolute. That is the project's standing rule and it applies here even though
// this one does read back: a flip sent while the page was stale would turn the light off in the dark.
async function refreshKeylight(){
  let d;
  try { d = await get("/light/keylight"); }
  catch(e){ fill("keylight", [note("The keyboard light is not readable.")]); return; }
  const k = d.keylight || {};
  const nodes = [];

  const head = document.createElement("div");
  head.className = "row";
  head.style.cssText = "align-items:center;gap:12px;padding:2px 0 6px";
  const label = document.createElement("div");
  label.textContent = k.on
    ? ("On — " + (d.leds || 0) + " LEDs along the bottom")
    : "Off";
  label.style.cssText = "font-size:13px;flex:1";
  // A swatch of what the light actually is, so "warmth 0.65" has something to mean.
  const swatch = document.createElement("span");
  const rgb = d.rgb || [0,0,0];
  swatch.style.cssText = "width:34px;height:18px;border-radius:5px;flex:none;" +
    "border:1px solid var(--line);background:rgb(" + rgb.join(",") + ")";
  swatch.title = "rgb(" + rgb.join(",") + ")";
  head.append(label, swatch, chip(k.on ? "On" : "Off", !!k.on,
    () => post("/light/keylight?on=" + (k.on ? "false" : "true"))));
  nodes.push(head);

  for(const r of [
    {key:"brightness", label:"Brightness", min:0, max:255, step:1, value:k.brightness},
    {key:"warmth", label:"Warmth", min:0, max:1, step:0.05, value:k.warmth},
  ]){
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:center;gap:12px;padding:6px 0";
    const name = document.createElement("div");
    name.textContent = r.label;
    name.style.cssText = "font-size:13px;width:150px;flex:none";
    const inp = document.createElement("input");
    inp.type = "range";
    inp.min = r.min; inp.max = r.max; inp.step = r.step;
    inp.value = r.value;
    inp.style.flex = "1";
    const val = document.createElement("code");
    val.textContent = inp.value;
    val.style.cssText = "font-size:11.5px;color:var(--dim);width:52px;text-align:right;flex:none";
    inp.addEventListener("input", () => { val.textContent = inp.value; });
    // `change`, not `input`: every write is a settings-file write, and a drag would otherwise make
    // fifty of them. Same rule as the calibration sliders.
    inp.addEventListener("change", async () => {
      try{ await post("/light/keylight?" + r.key + "=" + encodeURIComponent(inp.value));
           say(""); await refreshKeylight(); }
      catch(e){ say(String(e.message || e), true); await refreshKeylight(); }
    });
    row.append(name, inp, val);
    nodes.push(row);
  }
  fill("keylight", nodes);
}

// ── Keyboard shortcuts ──────────────────────────────────────────────────────
//
// These are GNOME's own custom keybindings, not an Orbit-internal table — see `shortcuts.rs`. So the
// section deliberately says so: a user who later wonders where a shortcut came from should find it in
// Settings → Keyboard rather than only here.
//
// The key is typed rather than captured. Capturing would mean grabbing the keyboard inside this page,
// and a browser cannot see <Super> at all — the compositor takes it first — so a capture box would
// silently refuse exactly the modifier most of these shortcuts want.
async function refreshShortcuts(){
  let d;
  try { d = await get("/desk/shortcuts"); }
  catch(e){
    fill("sc-list", [note("GNOME's keyboard settings are not readable from here.")]);
    return;
  }
  document.getElementById("sc-note").textContent = d.error || d.note || "";

  const sel = document.getElementById("sc-action");
  // Rebuilt only when empty, so a refresh cannot reset a half-made choice under the pointer.
  if(!sel.options.length){
    for(const a of d.actions || []){
      const o = document.createElement("option");
      o.value = a.id;
      o.textContent = a.label;
      sel.append(o);
    }
  }

  const nodes = [];
  for(const s of d.shortcuts || []){
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:center;justify-content:space-between;gap:12px;" +
                        "padding:7px 0;border-bottom:1px solid var(--line)";
    const left = document.createElement("div");
    left.style.cssText = "font-size:13px";
    left.textContent = s.label;
    const key = document.createElement("code");
    key.textContent = s.binding || "(no key)";
    key.style.cssText = "font-size:12px;color:var(--dim);background:var(--chip);" +
                        "border:1px solid var(--line);border-radius:6px;padding:3px 7px";
    const del = chip("Remove", false, () => post(
      "/desk/shortcuts/delete?path=" + encodeURIComponent(s.path)));
    const right = document.createElement("div");
    right.className = "row";
    right.style.cssText = "align-items:center;gap:10px";
    right.append(key, del);
    row.append(left, right);
    nodes.push(row);
  }
  if(!nodes.length)
    nodes.push(note("No Orbit shortcuts yet. Pick an action, type a key combination, Bind."));
  fill("sc-list", nodes);
}

document.getElementById("sc-save").addEventListener("click", async () => {
  const action = document.getElementById("sc-action").value;
  const key = document.getElementById("sc-key").value.trim();
  if(!key){ say("type a key combination first, like <Super><Shift>l", true); return; }
  try{
    const r = await post(`/desk/shortcuts/set?action=${encodeURIComponent(action)}` +
                         `&binding=${encodeURIComponent(key)}`);
    document.getElementById("sc-key").value = "";
    // A remap silences the old key, and that is worth a sentence rather than being left to be
    // discovered by pressing it.
    say(r.replaced
      ? `${r.label} is now ${r.binding}. ${r.replaced} no longer does anything.`
      : "");
    await refreshShortcuts();
  }catch(e){ say(String(e.message || e), true); }
});

// ── The extension's own preferences ─────────────────────────────────────────
//
// These are GSettings keys the running Shell is already watching, so a write lands in the popup at
// once. That is worth saying on the page, because it is the opposite of how changed extension *JS*
// behaves — that needs a logout, and has caught us twice.
//
// The list is built from what the daemon reports rather than hardcoded here: the labels, the help
// text and the integer bounds all come from `/desk/prefs`, so adding a key is a one-line change in
// `deskprefs.rs` and this page picks it up.
async function refreshPrefs(){
  let d;
  try { d = await get("/desk/prefs"); }
  catch(e){
    fill("prefs", [note("The extension's settings are not readable — is it installed?")]);
    return;
  }
  document.getElementById("prefsnote").textContent = d.note || "";
  const nodes = [];
  for(const p of d.prefs || []){
    const row = document.createElement("div");
    row.className = "row";
    row.style.cssText = "align-items:baseline;justify-content:space-between;gap:12px;" +
                        "padding:7px 0;border-bottom:1px solid var(--line)";
    const left = document.createElement("div");
    const name = document.createElement("div");
    name.textContent = p.label;
    name.style.cssText = "font-size:13px";
    const help = document.createElement("div");
    help.textContent = p.help;
    help.style.cssText = "color:var(--dim);font-size:11.5px;margin-top:2px;max-width:44ch";
    left.append(name, help);
    row.append(left);

    if(p.kind === "bool"){
      // The chip says what is true now, not what clicking will do — the same rule the popup follows,
      // and the reason `relay-on`/`relay-off` exist rather than a bare toggle.
      const b = chip(p.value ? "On" : "Off", !!p.value, async () => {
        await post(`/desk/prefs?key=${encodeURIComponent(p.key)}&value=${p.value ? "false" : "true"}`);
        await refreshPrefs();
      }, false, true);
      b.style.minWidth = "58px";
      row.append(b);
    } else {
      const inp = document.createElement("input");
      inp.type = "number";
      inp.min = p.min; inp.max = p.max; inp.value = p.value;
      inp.style.cssText = "font:inherit;font-size:13px;width:72px;color:var(--fg);" +
        "background:var(--chip);border:1px solid var(--line);border-radius:8px;padding:6px 8px";
      // `change`, not `input` — one write when the field is left alone, rather than one per keystroke
      // while a two-digit number is being typed (which would briefly write the first digit).
      inp.addEventListener("change", async () => {
        try{
          const r = await post(
            `/desk/prefs?key=${encodeURIComponent(p.key)}&value=${encodeURIComponent(inp.value)}`);
          // Show what was actually stored. The daemon reads the key back after writing it, so a value
          // the schema clamped shows as clamped instead of as what was typed.
          inp.value = r.value;
          say("");
        }catch(e){
          inp.value = p.value;
          say(String(e.message || e), true);
        }
      });
      row.append(inp);
    }
    nodes.push(row);
  }
  fill("prefs", nodes);
}

function note(text){
  const sp = document.createElement("span");
  sp.style.cssText = "color:var(--dim);font-size:13px";
  sp.textContent = text;
  return sp;
}

async function refreshLimits(){
  let d = {limitations: []};
  try { d = await get("/limitations"); } catch(e) {}
  const items = (d.limitations || []).map(t => {
    const li = document.createElement("li");
    li.textContent = t;
    return li;
  });
  if(!items.length){
    const li = document.createElement("li");
    li.textContent = "Nothing is currently degraded.";
    items.push(li);
  }
  fill("limits", items);
}

// ── Notification exclusions ─────────────────────────────────────────────────
//
// The picker's source is the categoriser's own audit trail rather than a list of package names to type:
// you exclude apps you have seen, which is the only version of this that is usable.
async function refreshApps(){
  const [ex, labels] = await Promise.allSettled([
    get("/notifications/excluded"), get("/notification/labels"),
  ]);
  const excluded = new Set((ex.status === "fulfilled" && ex.value.excluded) || []);
  const seen = labels.status === "fulfilled" ? labels.value : null;
  const host = document.getElementById("apps");

  const rows = Array.isArray(seen) ? seen : (seen && seen.labels) || [];
  // Newest-first by count is the wrong order here: the reason to open this section is a *noisy* app, so
  // the noisiest goes first. Ties by name so the order is stable between polls and rows do not swap
  // under the pointer — the same complaint the phone's source list had.
  rows.sort((a,b) => (b.count||0) - (a.count||0) || String(a.app_name||"").localeCompare(String(b.app_name||"")));

  if(!rows.length){
    const p = document.createElement("p");
    p.style.cssText = "color:var(--dim);font-size:13px;margin:0";
    p.textContent = "Nothing received yet, so there is nothing to choose between.";
    host.replaceChildren(p);
    return;
  }
  const table = document.createElement("table");
  for(const r of rows){
    const pkg = r.package || "";
    const tr = document.createElement("tr");
    for(const text of [r.app_name || pkg, r.class || "", String(r.count || 0)]){
      const td = document.createElement("td"); td.textContent = text; tr.appendChild(td);
    }
    const td = document.createElement("td");
    const off = excluded.has(pkg);
    td.appendChild(chip(off ? "Excluded" : "Allowed", off,
      () => post("/notifications/excluded?package=" + encodeURIComponent(pkg) +
                 "&excluded=" + (off ? "0" : "1"))));
    tr.appendChild(td);
    table.appendChild(tr);
  }
  host.replaceChildren(table);
}

refresh().catch(e => say(String(e.message || e), true));
setInterval(() => refresh().catch(e => say(String(e.message || e), true)), 4000);
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    /// The token must actually be substituted, and no placeholder may survive.
    ///
    /// The failure this guards is silent and total: a page served with the literal `__TOKEN__` looks
    /// perfect, reads every public route, and fails every write with 403 — which reads as "the controls
    /// do not work" rather than as a templating bug.
    #[test]
    fn the_token_is_substituted_and_the_placeholder_is_gone() {
        let out = page("abc123");
        assert!(out.contains("const TOKEN = \"abc123\""));
        assert!(!out.contains("__TOKEN__"), "a placeholder survived into the page");
    }

    /// Exactly once. Twice would mean a second, stale copy that could disagree after an edit.
    ///
    /// A deliberately unlikely value: the first version of this test searched for `"tok"`, which is a
    /// substring of the word "token" that appears in the page's own comments, so it counted four and
    /// failed on prose rather than on code. A test whose subject can occur by accident is not testing
    /// what it claims to.
    #[test]
    fn the_token_appears_exactly_once() {
        const UNIQUE: &str = "zzTOKENSENTINELzz";
        assert_eq!(page(UNIQUE).matches(UNIQUE).count(), 1);
    }

    /// Every section the page is supposed to carry.
    ///
    /// A list rather than one big assert so a failure names the missing section. These are the things a
    /// careless edit to a 250-line string literal silently drops.
    #[test]
    fn the_page_carries_every_section() {
        let out = page("t");
        for marker in [
            "Barycentre",
            "Lights &amp; fan",
            "LED strip",
            "Schedules",
            "Which apps reach this desktop",
            "refreshSchedules",
            "refreshApps",
            "/esp/relay/set",
            "/esp/alarms/set",
            "/notifications/excluded",
            "/light/brightness",
            "/light/presets/apply",
            "/desk/prefs",
            "/desk/shortcuts",
            "/light/calibration",
            "/light/keylight",
            "Keyboard light",
            "/btaudio",
            "/voice",
            "/voice/mics",
            ">Voice ",
            "Phone's sound here",
            "Strip calibration",
            "Keyboard shortcuts",
            "Known limitations",
            "input type=\"color\"",
        ] {
            assert!(out.contains(marker), "the page no longer contains {marker:?}");
        }
    }

    /// The page must not grow a CORS-shaped hole or an external dependency.
    ///
    /// Both would break the reasoning in the module note: the token is safe in this page only because no
    /// other origin can read it, and the page is trustworthy only because nothing it runs came from
    /// somewhere else. Cheap to check, and the check is the only thing that would notice.
    #[test]
    fn the_page_is_self_contained() {
        let out = page("t");
        assert!(!out.contains("Access-Control"), "the page mentions CORS");
        assert!(!out.contains("http://") || !out.contains("<script src"), "external script");
        assert!(!out.contains("https://"), "the page reaches off this machine");
        // Assignments only. The page *mentions* innerHTML in a comment saying not to use it, and a
        // naive substring check fails on that comment — which is how a rule about code ends up
        // enforced against prose. Anything that actually writes markup shows up as an assignment.
        for bad in ["innerHTML =", "innerHTML=", "outerHTML =", "insertAdjacentHTML"] {
            assert!(!out.contains(bad), "the page writes markup via {bad:?}; some strings come from the phone");
        }
    }
}
