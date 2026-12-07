#pragma once

// The web UI lives here, NOT in the .ino, and that placement is load-bearing.
// Arduino's preprocessor generates C++ prototypes from the .ino and does not
// understand raw string literals: it saw the page's JavaScript `function foo() {`
// declarations, decided they were C++ functions, and injected `#line` directives
// plus fake forward declarations straight into the served HTML. Header files are
// passed through untouched, so keeping the literal here avoids that entirely.

const char webpageUI[] PROGMEM = R"rawliteral(
<!DOCTYPE html>
<!-- en-GB, not en: Chromium picks the date/time input format from the element's
     language, so this is what renders the picker as 24-hour instead of AM/PM. -->
<html lang="en-GB">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="theme-color" content="#0f1115">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-title" content="Room">
<link rel="icon" href="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'><circle cx='8' cy='8' r='7' fill='%234facfe'/></svg>">
<title>Room Control</title>
<style>
*{box-sizing:border-box}
:root{--bg:#0f1115;--card:#1b1e25;--line:#2b303a;--in:#141821;--txt:#e6ebf2;--mut:#8b95a5;--acc:#4facfe;--ok:#22c55e;--warn:#f59e0b;--bad:#ef4444}
@media(prefers-color-scheme:light){:root{--bg:#f4f6fa;--card:#fff;--line:#dde3ec;--in:#eff2f7;--txt:#141922;--mut:#66707f}}
body{margin:0;padding:16px 12px 44px;font:15px/1.45 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;background:var(--bg);color:var(--txt);-webkit-tap-highlight-color:transparent}
.wrap{max-width:660px;margin:0 auto}
h1{font-size:21px;font-weight:600;margin:0 0 10px}
h2{font-size:12px;font-weight:600;text-transform:uppercase;letter-spacing:.09em;color:var(--mut);margin:24px 0 9px}
.bar{display:flex;flex-wrap:wrap;gap:6px}
.chip{background:var(--card);border:1px solid var(--line);border-radius:999px;padding:5px 11px;font-size:11px;color:var(--mut);white-space:nowrap}
.chip b{color:var(--txt);font-weight:600}
.chip.warn{border-color:var(--warn);color:var(--warn)}
.dot{display:inline-block;width:7px;height:7px;border-radius:50%;background:var(--bad);margin-right:5px}
.dot.on{background:var(--ok)}
.g{display:grid;gap:8px}
.g2{grid-template-columns:repeat(2,1fr)}
.g3{grid-template-columns:repeat(3,1fr)}
.g5{grid-template-columns:repeat(5,1fr)}
.ga{grid-template-columns:repeat(auto-fit,minmax(86px,1fr))}
button{font:inherit;color:var(--txt);background:var(--card);border:1px solid var(--line);border-radius:12px;padding:15px 10px;cursor:pointer;transition:transform .12s,border-color .12s}
button:active{transform:scale(.96)}
button:hover{border-color:var(--acc)}
.acc{border-color:var(--acc);color:var(--acc);font-weight:600}
.sm{padding:10px 8px;font-size:13px}
.card{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:12px;margin-bottom:10px}
.card.dirty{border-color:var(--warn)}
.row{display:flex;align-items:center;gap:8px}
.sp{justify-content:space-between}
.pre{display:grid;grid-template-columns:repeat(3,1fr);gap:4px;margin:10px 0 0}
.pre button{padding:7px 4px;font-size:11px;border-radius:8px;background:var(--in)}
.pre button.on{border-color:var(--acc);color:var(--acc);font-weight:600}
.days{display:grid;grid-template-columns:repeat(7,1fr);gap:4px;margin:6px 0 11px}
.day{padding:10px 0;font-size:12px;border-radius:9px;background:var(--in);border:1px solid var(--line);color:var(--mut)}
.day.on{background:var(--acc);border-color:var(--acc);color:#04121f;font-weight:700}
input[type=time],select{font:inherit;background:var(--in);color:var(--txt);border:1px solid var(--line);border-radius:10px;padding:10px}
input[type=time]{font-size:19px;font-variant-numeric:tabular-nums;letter-spacing:.5px}
select{flex:1;min-width:0}
.act{display:flex;gap:6px;align-items:center;margin-top:6px}
.x{flex:0 0 38px;padding:10px 0;background:var(--in);color:var(--bad);border-radius:9px;font-size:15px}
.addact{width:100%;padding:9px;font-size:12px;background:var(--in);border-style:dashed;color:var(--mut);margin-top:6px;border-radius:9px}
.sw{position:relative;width:46px;height:26px;flex:0 0 46px}
.sw input{opacity:0;width:100%;height:100%;margin:0}
.sl{position:absolute;inset:0;background:#3a4150;border-radius:999px;pointer-events:none;transition:.2s}
.sl:after{content:"";position:absolute;width:20px;height:20px;left:3px;top:3px;background:#fff;border-radius:50%;transition:.2s}
.sw input:checked+.sl{background:var(--ok)}
.sw input:checked+.sl:after{transform:translateX(20px)}
.mut{color:var(--mut);font-size:12px}
.nx{color:var(--acc);font-size:12px;font-weight:600}
.del{background:none;border:none;color:var(--bad);padding:9px;font-size:13px}
.save{background:var(--ok);border-color:var(--ok);color:#03210f;font-weight:700}
.save[disabled]{background:none;border-color:var(--line);color:var(--mut);font-weight:400}
.log{font:12px/1.55 ui-monospace,SFMono-Regular,Menlo,monospace;background:var(--card);border:1px solid var(--line);border-radius:12px;padding:10px;max-height:200px;overflow-y:auto}
.ev{display:flex;gap:8px;padding:2px 0}
.ev .tm{color:var(--mut);flex:0 0 40px}
.ev .sr{color:var(--acc);flex:0 0 44px}
.toast{position:fixed;left:50%;bottom:22px;transform:translate(-50%,16px);background:var(--ok);color:#03210f;font-weight:700;padding:11px 22px;border-radius:999px;opacity:0;transition:.25s;pointer-events:none;font-size:14px}
.toast.show{opacity:1;transform:translate(-50%,0)}
.toast.err{background:var(--bad);color:#fff}
</style>
</head>
<body><div class="wrap">
<h1>Room Control</h1>
<div class="bar" id="bar"><div class="chip">connecting&hellip;</div></div>

<h2>Lights &amp; Fan</h2>
<div class="g g2">
<button onclick="c('/toggleRelay?relay=1')">Main Light</button>
<button onclick="c('/toggleRelay?relay=2')">Night Light</button>
<button onclick="c('/toggleRelay?relay=3')">Fan Power</button>
<button class="acc" onclick="c('/wakeSystem')">Wake PC</button>
</div>

<h2>Fan Speed</h2>
<div class="g g5">
<button class="sm" onclick="c('/changeSpeed?speed=0')">Off</button>
<button class="sm" onclick="c('/changeSpeed?speed=1')">1</button>
<button class="sm" onclick="c('/changeSpeed?speed=2')">2</button>
<button class="sm" onclick="c('/changeSpeed?speed=3')">3</button>
<button class="sm" onclick="c('/changeSpeed?speed=4')">4</button>
</div>

<h2>Scenes</h2>
<div class="g g3">
<button class="sm" onclick="c('/dim?mode=0')">Dim All</button>
<button class="sm" onclick="c('/dim?mode=1')">Dim Lights</button>
<button class="sm" onclick="c('/dim?mode=2')">Undim</button>
</div>

<h2>Air Conditioner</h2>
<div class="g ga" id="ac"></div>

<h2>Schedules</h2>
<div id="alarms"></div>
<div class="g"><button class="acc" onclick="add()">+ Add Schedule</button></div>
<div class="row sp" style="margin-top:10px">
  <span class="mut">Gap between chained actions</span>
  <select id="stag" onchange="setStag(this.value)" style="flex:0 0 auto">
    <option value="5">0.5 s</option><option value="10">1.0 s</option>
    <option value="15">1.5 s</option><option value="20">2.0 s</option>
    <option value="30">3.0 s</option><option value="50">5.0 s</option>
  </select>
</div>

<h2>Activity</h2>
<div class="log" id="log"></div>
<div class="g" style="margin-top:9px"><button class="sm" onclick="wipe()">Clear All Schedules</button></div>

<div id="toast" class="toast"></div>
</div>
<script>
const AC = ['Power','Sweep','Turbo','Temp +','Temp -','Timer','Cool','Dry','Fan','Fan Spd','Sleep','Eco'];
// Flat list indexed by action id — must match runAction() in the firmware.
const ACT = ['Wake Laptop','Main Light ON','Night Light ON','Fan ON','Dim Everything',
 'Main Light OFF','Night Light OFF','Fan OFF','Dim Lights','Undim',
 'Fan Off','Fan Speed 1','Fan Speed 2','Fan Speed 3','Fan Speed 4',
 'AC Power','AC Sweep','AC Turbo','AC Temp +','AC Temp -','AC Timer',
 'AC Cool','AC Dry','AC Fan','AC Fan Speed','AC Sleep','AC Eco',
 'Strip Sunrise','Strip OFF'];

// Same ids, grouped for the picker. 29 flat options is unusable.
const ACT_GROUPS = [
  ['Lights',  [1, 5, 2, 6]],
  ['Fan',     [3, 7, 10, 11, 12, 13, 14]],
  ['Scenes',  [4, 8, 9]],
  ['Air Conditioner', [15, 21, 22, 23, 18, 19, 24, 16, 17, 20, 25, 26]],
  // The strip is on the other board, reached over HTTP. Sunrise is the reason this
  // group exists: a schedule here fires at the right minute whether or not the
  // laptop is awake.
  ['Strip',   [27, 28]],
  ['System',  [0]],
];
const DL = ['S','M','T','W','T','F','S'];
const DN = ['Sun','Mon','Tue','Wed','Thu','Fri','Sat'];
const MAXA = 4;
const PRE = [['Every day',127],['Weekdays',62],['Weekend',65]];
let data = [], nodes = {}, tt, dev = { min:-1, dow:-1, stag:15 }, lastMin = -1;

const pad = n => String(n).padStart(2,'0');
const get = id => data.find(x => x.id == id);

function toast(msg, err) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.className = 'toast show' + (err ? ' err' : '');
  clearTimeout(tt);
  tt = setTimeout(() => { t.className = 'toast'; }, 1700);
}

function c(url) {
  fetch(url)
    .then(r => { toast(r.ok ? 'Sent' : 'Rejected', !r.ok); if (r.ok) setTimeout(stat, 400); })
    .catch(() => toast('No response', 1));
}

const acts = a => Array.isArray(a.a) ? a.a : [a.a || 0];
const used = a => a.en || a.d || a.h || a.m || a.nw || acts(a).length > 1 || acts(a)[0];

function draw() {
  const box = document.getElementById('alarms');
  box.innerHTML = ''; nodes = {};
  const list = data.filter(used).sort((x,y) => (x.h*60+x.m) - (y.h*60+y.m));
  list.forEach(a => { const el = card(a); nodes[a.id] = el; box.appendChild(el); });
  if (!list.length) box.innerHTML = '<div class="mut" style="padding:2px 0 10px">No schedules yet &mdash; tap Add Schedule.</div>';
}

function fmtIn(mins) {
  if (mins < 1) return 'now';
  const d = Math.floor(mins/1440), h = Math.floor(mins%1440/60), m = mins%60;
  if (d) return `in ${d}d ${h}h`;
  if (h) return `in ${h}h ${m}m`;
  return `in ${m}m`;
}

function nextFire(a) {
  if (!a.en || dev.min < 0) return '';
  const slot = a.h*60 + a.m;
  if (a.ot) { let d = slot - dev.min; if (d < 0) d += 1440; return fmtIn(d); }
  if (!a.d) return '';
  for (let k = 0; k < 8; k++) {
    const day = (dev.dow + k) % 7;
    if (!(a.d & (1 << day))) continue;
    const d = k*1440 + slot - dev.min;
    if (d >= 0) return fmtIn(d);
  }
  return '';
}

// Always spells the time out in 24-hour form. The native picker's own rendering
// follows the browser/OS locale and can still show AM/PM on Firefox and iOS, so this
// line is the one place the schedule is guaranteed unambiguous.
function summary(a) {
  if (!a.en) return 'Disabled';
  const at = ` at ${pad(a.h)}:${pad(a.m)}`;
  if (a.ot) return `Once${at}, then self-disables`;
  if (!a.d) return 'No days selected &mdash; will not run';
  if (a.d == 127) return `Every day${at}`;
  if (a.d == 62) return `Weekdays${at}`;
  if (a.d == 65) return `Weekends${at}`;
  const l = []; for (let i = 0; i < 7; i++) if (a.d & (1 << i)) l.push(DN[i]);
  return l.join(', ') + at;
}

function card(a) {
  const A = acts(a);
  const d = document.createElement('div');
  d.className = 'card' + (a.dirty ? ' dirty' : '');
  const opts = v => ACT_GROUPS.map(([g, ids]) =>
    `<optgroup label="${g}">` +
    ids.map(i => `<option value="${i}"${v == i ? ' selected' : ''}>${ACT[i]}</option>`).join('') +
    '</optgroup>').join('');
  const rows = A.map((v,k) => `
      <div class="act">
        <select onchange="setAct(${a.id},${k},+this.value)">${opts(v)}</select>
        ${A.length > 1 ? `<button class="x" onclick="delAct(${a.id},${k})" title="Remove">&times;</button>` : ''}
      </div>`).join('');
  const pres = PRE.map(p => `<button class="${a.d == p[1] ? 'on' : ''}" onclick="setMask(${a.id},${p[1]})">${p[0]}</button>`).join('');
  const days = DL.map((t,i) => `<button class="day${(a.d & (1 << i)) ? ' on' : ''}" onclick="day(${a.id},${i})" title="${DN[i]}">${t}</button>`).join('');
  const nx = nextFire(a);
  d.innerHTML = `
    <div class="row sp">
      <label class="sw"><input type="checkbox" ${a.en ? 'checked' : ''} onchange="set(${a.id},'en',this.checked?1:0)"><span class="sl"></span></label>
      <input type="time" step="60" lang="en-GB" value="${pad(a.h)}:${pad(a.m)}" onchange="stime(${a.id},this.value)">
      <button class="del" onclick="del(${a.id})">Delete</button>
    </div>
    ${rows}
    ${A.length < MAXA ? `<button class="addact" onclick="addAct(${a.id})">+ Add another action</button>` : ''}
    ${A.length > 1 ? `<div class="mut" style="margin-top:6px">Runs in order, ${(dev.stag/10).toFixed(1)}s apart</div>` : ''}
    <div class="pre">${pres}</div>
    <div class="days">${days}</div>
    <div class="row sp">
      <label class="mut"><input type="checkbox" ${a.ot ? 'checked' : ''} onchange="set(${a.id},'ot',this.checked?1:0)"> One-time</label>
      <button class="sm save" ${a.dirty ? '' : 'disabled'} onclick="save(${a.id})">${a.dirty ? 'Save' : 'Saved'}</button>
    </div>
    <div class="row sp" style="margin-top:8px">
      <span class="mut">${summary(a)}</span><span class="nx">${nx}</span>
    </div>`;
  return d;
}

function redraw(id) { const el = card(get(id)); nodes[id].replaceWith(el); nodes[id] = el; }
function set(id, k, v) { const a = get(id); a[k] = v; a.dirty = 1; redraw(id); }
function stime(id, v) { const a = get(id), x = v.split(':'); a.h = +x[0]; a.m = +x[1]; a.dirty = 1; redraw(id); }
function day(id, i) { const a = get(id); a.d = (a.d & (1 << i)) ? a.d & ~(1 << i) : a.d | (1 << i); a.dirty = 1; redraw(id); }
function setMask(id, m) { const a = get(id); a.d = (a.d == m) ? 0 : m; a.dirty = 1; redraw(id); }
function setAct(id, k, v) { const a = get(id); const A = acts(a); A[k] = v; a.a = A; a.dirty = 1; redraw(id); }
function addAct(id) { const a = get(id); const A = acts(a); if (A.length >= MAXA) return; A.push(0); a.a = A; a.dirty = 1; redraw(id); }
function delAct(id, k) { const a = get(id); const A = acts(a); if (A.length < 2) return; A.splice(k,1); a.a = A; a.dirty = 1; redraw(id); }

function add() {
  const free = data.find(a => !used(a));
  if (!free) return toast('All 10 slots in use', 1);
  Object.assign(free, { en:1, h:7, m:0, d:127, ot:0, a:[1], nw:1, dirty:1 });
  draw();
}

function save(id) {
  const a = get(id);
  fetch(`/api/saveAlarm?id=${id}&en=${a.en}&h=${a.h}&m=${a.m}&d=${a.d}&ot=${a.ot}&a=${acts(a).join(',')}`)
    .then(r => { if (!r.ok) return toast('Save failed', 1); toast('Schedule saved'); load(); stat(); })
    .catch(() => toast('No response', 1));
}

function del(id) {
  if (!confirm('Delete this schedule?')) return;
  fetch('/api/clearAlarm?id=' + id).then(r => { toast(r.ok ? 'Deleted' : 'Failed', !r.ok); load(); stat(); });
}

function wipe() {
  if (!confirm('Reset and disable all 10 schedule slots?')) return;
  fetch('/api/clearAlarms').then(r => { toast(r.ok ? 'All cleared' : 'Failed', !r.ok); load(); stat(); });
}

function setStag(ds) {
  fetch('/api/setStagger?ds=' + ds).then(r => { toast(r.ok ? 'Gap updated' : 'Failed', !r.ok); dev.stag = +ds; draw(); });
}

function load() {
  return fetch('/api/getAlarms').then(r => r.json()).then(d => { data = d; draw(); })
    .catch(e => { showErr('schedules: ' + e.message); });
}

// A silent catch left the page stuck on "connecting…" with no clue why.
function showErr(msg) {
  document.getElementById('bar').innerHTML =
    `<div class="chip" style="border-color:var(--bad);color:var(--bad)">${msg}</div>`;
}

function dur(s) {
  const d = Math.floor(s/86400), h = Math.floor(s%86400/3600), m = Math.floor(s%3600/60);
  return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
}

function stat() {
  return fetch('/api/status').then(r => r.json()).then(s => {
    dev.min = s.min; dev.dow = s.dow; dev.stag = s.stag;
    document.getElementById('stag').value = s.stag;
    const odd = s.rst && s.rst.indexOf('Power') < 0 && s.rst.indexOf('External') < 0;
    document.getElementById('bar').innerHTML =
      `<div class="chip"><span class="dot${s.sync ? ' on' : ''}"></span><b>${s.t}</b>${s.sync ? '' : ' no NTP'}</div>`
      + `<div class="chip">Up <b>${dur(s.up)}</b></div>`
      + `<div class="chip">Heap <b>${(s.heap/1024).toFixed(1)}k</b></div>`
      + `<div class="chip">WiFi <b>${s.rssi}dBm</b></div>`
      + `<div class="chip${odd ? ' warn' : ''}">Boot <b>#${s.boots}</b> ${s.rst}</div>`
      + (s.q ? `<div class="chip warn">Queued <b>${s.q}</b></div>` : '')
      + `<div class="chip">${s.ip}</div>`;
    document.getElementById('log').innerHTML = s.log.length
      ? s.log.map(e => `<div class="ev"><span class="tm">${e.t}</span><span class="sr">${e.s}</span><span>${e.m}</span></div>`).join('')
      : '<div class="mut">No events recorded yet.</div>';
    // Refresh countdowns once a minute, but never while an edit is in flight.
    const busy = data.some(a => a.dirty) || ['INPUT','SELECT'].includes(document.activeElement.tagName);
    if (s.min != lastMin && !busy) { lastMin = s.min; draw(); }
  }).catch(e => { showErr('offline — ' + e.message); });
}

document.getElementById('ac').innerHTML =
  AC.map((t,i) => `<button class="sm" onclick="c('/ACcontrol?button=${i}')">${t}</button>`).join('');

// Strictly sequential. The ESP serves one connection at a time, so firing these
// in parallel makes them contend and the page never finishes loading.
(async () => {
  await stat();
  await load();
  setInterval(stat, 6000);
})();
</script>
</body>
</html>
)rawliteral";
