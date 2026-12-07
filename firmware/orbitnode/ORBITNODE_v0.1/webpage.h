// ─────────────────────────────────────────────────────────────────────────────
// webpage.h — the built-in control page.
//
// Same convention as firmware/nodemcu/NODEMCU_v1.4/webpage.h: one PROGMEM string, served from
// flash, no filesystem to get out of step with the firmware.
//
// ## Why there is a web UI at all
//
// docs/PROJECT_PLAN.md §9a.1 counted it as a cost of this whole exercise: "Replacing WLED
// loses its mature effects engine, web UI, and OTA update path. That is real work to re-earn,
// not a free swap." This is not WLED's UI and does not try to be. It exists so that the
// device is diagnosable and controllable from a browser with nothing else running — no
// daemon, no phone app, no orbitctl. That is the state you are in at 1am when something has
// gone wrong, and it is exactly when a UI is worth having.
//
// It is deliberately built out of the same endpoints every other client uses, rather than
// private ones. If this page can set an effect, so can the phone app, and a bug is visible in
// both rather than hiding in one.
//
// The realtime line at the top is the important part. It reports whether frames are arriving,
// from where, and whether they are being *ignored* because of live-override — the state
// docs/archive/TASKS.md describes as "accepted, stored, and invisible — worse than failing, because it
// looks like it worked."
// ─────────────────────────────────────────────────────────────────────────────
#pragma once

#include <Arduino.h>

static const char ORBIT_NODE_PAGE[] PROGMEM = R"HTML(<!doctype html>
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Orbit Node</title>
<style>
:root{color-scheme:dark light}
body{font:15px/1.5 system-ui,sans-serif;margin:0;padding:18px;max-width:640px;margin-inline:auto;
 background:#14161a;color:#e8eaed}
h1{font-size:19px;margin:0 0 4px}
.sub{color:#9aa0a6;font-size:13px;margin-bottom:16px}
.card{background:#1e2126;border:1px solid #2c3036;border-radius:10px;padding:14px;margin-bottom:12px}
.row{display:flex;align-items:center;gap:10px;flex-wrap:wrap}
label{font-size:13px;color:#9aa0a6;min-width:78px}
input[type=range]{flex:1;min-width:150px}
button{background:#2c3036;color:#e8eaed;border:1px solid #3a3f47;border-radius:7px;
 padding:7px 12px;font:inherit;cursor:pointer}
button:hover{background:#363b42}
button.on{background:#2f6feb;border-color:#2f6feb}
select{background:#2c3036;color:#e8eaed;border:1px solid #3a3f47;border-radius:7px;padding:6px;font:inherit;flex:1}
.sw{display:flex;flex-wrap:wrap;gap:7px;margin-top:4px}
.sw i{width:30px;height:30px;border-radius:50%;cursor:pointer;border:2px solid #3a3f47;display:block}
.live{font-size:13px;padding:9px 11px;border-radius:8px;background:#22262c;border:1px solid #2c3036}
.live b{color:#7fd18b}
.warn{border-color:#8a5a1a;background:#2a2117}
.warn b{color:#e8b339}
code{color:#9aa0a6;font-size:12px}
</style>
<h1>Orbit Node</h1>
<div class="sub" id="sub">connecting…</div>

<div class="live" id="live">…</div>

<div class="card">
  <div class="row">
    <button id="pow">Power</button>
    <label for="bri">Brightness</label>
    <input type="range" id="bri" min="1" max="255">
    <span id="brival" code>—</span>
  </div>
</div>

<div class="card">
  <label>Colour</label>
  <div class="sw" id="sw"></div>
</div>

<div class="card">
  <div class="row"><label for="fx">Effect</label><select id="fx"></select></div>
  <div class="row" style="margin-top:9px"><label for="pal">Palette</label><select id="pal"></select></div>
  <div class="row" style="margin-top:9px"><label for="sx">Speed</label><input type="range" id="sx" min="0" max="255"></div>
  <div class="row" style="margin-top:9px"><label for="ix">Intensity</label><input type="range" id="ix" min="0" max="255"></div>
</div>

<div class="card">
  <div class="row">
    <label for="lor">Live override</label>
    <select id="lor">
      <option value="0">0 — streaming wins</option>
      <option value="1">1 — ignore until stream stops</option>
      <option value="2">2 — ignore until reboot</option>
    </select>
  </div>
  <div class="sub" style="margin:8px 0 0">Set 1 to take the strip back while the laptop is streaming ambient colour.</div>
</div>

<script>
// The same twelve swatches as the phone app and the physical button, so all three agree.
const SW=[["Warm","#ffa000"],["White","#ffffff"],["Red","#ff0000"],["Orange","#ff5000"],
["Yellow","#ffff00"],["Gold","#ffc828"],["Lime","#b4ff00"],["Green","#00ff3c"],
["Cyan","#00c8ff"],["Blue","#003cff"],["Purple","#aa00ff"],["Pink","#ff0082"]];

let st={}, busy=false;

const post=async o=>{
  busy=true;
  try{ st=await (await fetch('/json/state',{method:'POST',headers:{'Content-Type':'application/json'},
        body:JSON.stringify(o)})).json(); paint(); }
  finally{ busy=false; }
};

// Effect and palette names come from the device, never from a list baked into this page —
// the same reason the phone app fetches them: a firmware update must not desync the lists.
const boot=async()=>{
  const all=await (await fetch('/json')).json();
  st=all.state;
  fill('fx',all.effects); fill('pal',all.palettes);
  document.getElementById('sub').textContent=
    all.info.product+' '+all.info.orbit+' · '+all.info.leds.count+' LEDs · '+all.info.ip;
  SW.forEach(([n,c])=>{
    const i=document.createElement('i');
    i.style.background=c; i.title=n;
    i.onclick=()=>{const m=c.match(/\w\w/g).map(x=>parseInt(x,16));
      post({on:true,seg:[{id:0,col:[m]}]});};
    document.getElementById('sw').appendChild(i);
  });
  paint(); setInterval(tick,1500);
};

// "RSVD" slots are real entries in the device's list (index == effect id), so they are shown
// as disabled rather than removed — removing them would make the index stop meaning the id.
const fill=(id,names)=>{
  const s=document.getElementById(id);
  names.forEach((n,i)=>{
    if(n==='RSVD') return;
    const o=document.createElement('option'); o.value=i; o.textContent=i+' · '+n; s.appendChild(o);
  });
  s.onchange=()=>post({seg:[{id:0,[id]:+s.value}]});
};

const paint=()=>{
  document.getElementById('pow').className=st.on?'on':'';
  document.getElementById('bri').value=st.bri;
  document.getElementById('brival').textContent=st.bri;
  const g=st.seg&&st.seg[0]||{};
  document.getElementById('fx').value=g.fx;
  document.getElementById('pal').value=g.pal;
  document.getElementById('sx').value=g.sx;
  document.getElementById('ix').value=g.ix;
  document.getElementById('lor').value=st.lor;
};

const tick=async()=>{
  if(busy) return;
  const s=await (await fetch('/api/status')).json();
  const el=document.getElementById('live');
  const rt=s.realtime;
  if(rt.overridden>0&&rt.lor!==0)
    el.innerHTML='<b>Ignoring '+rt.source+'</b> — live override is '+rt.lor+
      ', so '+rt.overridden+' frames were received and deliberately not shown.', el.className='live warn';
  else if(rt.holding)
    el.innerHTML='<b>Streaming</b> from '+rt.source+' — '+rt.frames+' frames.', el.className='live';
  else
    el.innerHTML='<b>Standalone</b> — effect '+s.effect.name+
      (s.audio.mic?', mic ready':', no mic')+'. '+rt.frames+' frames since boot.', el.className='live';
  if(s.leds.on&&s.leds.effective_brightness===0)
    el.innerHTML+=' Brightness is 0, so nothing will be visible.';
  st.on=s.leds.on; st.bri=s.leds.brightness; st.lor=rt.lor; paint();
};

document.getElementById('pow').onclick=()=>post({on:!st.on});
document.getElementById('bri').oninput=e=>{document.getElementById('brival').textContent=e.target.value};
document.getElementById('bri').onchange=e=>post({bri:+e.target.value});
document.getElementById('sx').onchange=e=>post({seg:[{id:0,sx:+e.target.value}]});
document.getElementById('ix').onchange=e=>post({seg:[{id:0,ix:+e.target.value}]});
document.getElementById('lor').onchange=e=>post({lor:+e.target.value});
boot();
</script>
)HTML";
