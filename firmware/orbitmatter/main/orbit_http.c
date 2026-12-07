// orbit_http.c — the node's HTTP surface on `esp_http_server`.
//
// Ported from `firmware/orbitnode/ORBITNODE_v0.1/api.h`. Read `orbit_http.h` first for the contract
// this owes its three existing clients; this file is about how that contract is met without Arduino
// and without ArduinoJson.
//
// ── What changed, and why ─────────────────────────────────────────────────────────────────────────
//
// **Synchronous is no longer a choice; it is what `esp_http_server` already is.** api.h argued at
// length for the stock synchronous `WebServer` over WLED's async one, because
// `docs/archive/RECON.md` §6.3 measured 0 of 15 HTTP requests answered while pixels streamed.
// `esp_http_server` runs exactly one task servicing all sockets in turn, so that property is
// preserved for free — and it is what makes the single response buffer below safe: two handlers can
// never run at once. That is a property of the server, not an assumption about the clients, and if
// anyone ever sets `HTTPD_QUEUE_WORK_BLOCKING` work queues loose in here it stops being true.
//
// **cJSON in, hand-written out — and I had that backwards at first.** The first draft of this file
// hand-rolled a scanner for *both* directions, on the belief that ESP-IDF 6.0 having dropped cJSON
// from its core components meant it was unavailable. It is not: `espressif/cjson` is a declared
// dependency of `esp_matter` itself, so it is already resolved into
// `managed_components/espressif__cjson/` and its header is on the include path. Nothing referenced it
// before this, so `--gc-sections` was dropping it and linking it costs a real ~30 KB of flash — which
// is affordable at 1350 KiB used of a 1920 KiB slot. Flash is not the binding constraint here; heap
// is.
//
// So **incoming bodies go through cJSON**. A POST body is the one input in this file that is
// client-supplied, where malformed is expected rather than theoretical, and where the structure is
// nested — a WLED state object has `"bri"` at the root *and* inside `seg[0]`, meaning different
// things, so a key-anywhere search would apply a segment brightness to the master brightness and look
// from every direction like the app's slider being haunted. `relay_state_parse.c`'s `strstr` scanner
// is safe only because its input comes from exactly one `snprintf` in the ESP8266's `handleState()`;
// copying its shape here would have been the wrong lesson to draw from it.
//
// **Outgoing documents stay hand-written**, appended byte by byte by the `sb_*` writer. Three clients
// depend on the field names being byte-identical, so building an object tree only to serialise a
// shape that is already fixed would hand that to a printer's formatting choices, and would churn the
// heap in the window where heap is tightest.
//
// **No allocation on the response side at all.** Every document is built in one `char` array on the
// httpd task's stack — no `malloc` on any GET path. The Arduino version kept a single reserved
// `String` for the same reason: heap fragmentation on a device expected to run for months is a
// slow-motion crash rather than an error. The one path that does allocate is a POST body's cJSON
// tree, which is freed before the reply is built, so the two never overlap.
//
// ── Heap accounting, since heap is the binding constraint ─────────────────────────────────────────
//
// ~36 KiB free at bootup, ~102-112 KiB once commissioning releases BLE. This module is started after
// commissioning (see `orbit_http.h`) and costs, all of it inside `httpd_start()` and all of it
// returned by `httpd_stop()`:
//
//   task stack                8192 B   raised from the 4096 B default; see ORBIT_HTTP_BUF below
//   struct httpd_data        ~ 900 B   includes the 513 B `req->uri` array and the config copy
//   socket db                 ~800 B   4 sockets x ~200 B (128 B pending-data buffer each)
//   uri handler table          ~ 60 B   8 pointers, plus a malloc'd httpd_uri_t + strdup'd URI each
//   response header table       64 B
//   error handler table         68 B
//   request scratch          ≤1024 B   grown on demand per request, freed with the request
//   cJSON parse tree        ≤~10 KiB   POST /json/state only, freed before the reply is built
//   ------------------------------------
//   steady                   ~10.1 KiB
//   peak, GET                ~11.1 KiB
//   peak, worst-case POST    ~21 KiB   see ORBIT_HTTP_BODY_MAX for why that ceiling is where it is
//
// Plus lwIP's own per-socket cost, which is not ours and is charged whether we listen or not.
//
// Static cost is 6334 B of `.rodata` for the built-in page and ~0.7 KiB for the effect and palette
// name tables, plus whatever of cJSON the linker keeps (~30 KB, and it was being garbage-collected
// out until this file referenced it) — all flash, not RAM.
//
// The one number worth arguing about is the 8 KiB stack. ORBIT_HTTP_BUF is 2560 B of it; the rest is
// httpd's own frames, `wifi_ap_record_t` (~370 B, taken on the /api/status path), cJSON's recursive
// descent, and lwIP's `send()` beneath `httpd_resp_send`. 4096 would not survive the 2560 B buffer,
// and the alternative — a `static` buffer in `.bss` — costs the same RAM but never gives it back on
// `orbit_http_stop()`.
//
// ── Two guards on the parse, both about heap and stack rather than correctness ────────────────────
//
// cJSON allocates roughly one 40-byte node per value, so left alone the cost of a parse is chosen by
// whoever sends the body. Both limits exist to take that choice back, and neither is reachable by any
// client that exists:
//
//   **ORBIT_HTTP_BODY_MAX, 512 bytes.** The largest body any real client sends is the phone app's
//   `{"on":true,"seg":[{"id":0,"col":[[255,160,0]]}]}` — 48 bytes. 512 is ten times that. The worst
//   case it still admits is ~256 nodes of `0,`, about 10 KiB of transient heap, which the
//   post-commissioning window absorbs. A 4 KiB body of the same would not be, and neither would it
//   be diagnosable: the failure would be an allocation somewhere else in the firmware.
//
//   **`json_depth_ok()`, 8 levels.** `CONFIG_CJSON_NESTING_LIMIT` is 1000 in this project's
//   `sdkconfig` (a file this port is not allowed to touch) and cJSON's parser recurses once per
//   level, so a body of `[[[[[…` a few hundred deep would overflow the httpd task's 8 KiB stack long
//   before cJSON's own limit noticed. The pre-scan is iterative and costs one pass over at most 512
//   bytes. A WLED state object reaches depth 5 — root, `seg`, `seg[0]`, `col`, `col[0]` — so 8 is
//   slack rather than a ceiling anyone will meet.
//
// ── What could not be ported ──────────────────────────────────────────────────────────────────────
//
// * **`POST /api/mic`.** `orbit_state.h` drops `audio.h` and the `MIC_*` configuration outright, and
//   voice was halted on 2026-08-31. The route is answered with a 503 and a sentence saying so, rather
//   than a 404, because "this firmware does not have that any more" and "you typed the URL wrong" are
//   different problems and only one of them is worth someone's afternoon.
// * **The sparkle power transition.** api.h funnelled every power change through `setPower()` so the
//   encoder button and the API produced the same dissolve. That funnel now belongs to whatever renders
//   frames; from here a power change is a write to `orbit_node_state_t.on` and nothing more.
// * **`effectSelected(fx)`**, which reset per-effect state on a change. Same reason: it is the effect
//   engine's, and the engine is not in this contract.
// * **`FastLED.getFPS()`** and **whether the realtime UDP listener is bound**. Neither is reachable
//   through `orbit_state.h`.
//
// Which brings up a rule this file follows and states once here: **a field this module cannot know is
// emitted as `null`, never as a plausible zero.** A `"fps":0` is indistinguishable from a stalled
// renderer and would be believed. `"fps":null` is visibly a gap. The audio fields are the exception
// and are *not* null: there is genuinely no microphone in this firmware, so `false` and `0` are the
// truth rather than a placeholder.
//
// ── Checked against the real headers, not from memory ─────────────────────────────────────────────
//
// ESP-IDF v6.0.2 (`~/esp/esp-idf`, version.txt). Things read out of the source rather than assumed:
//
// * `httpd_find_uri_handler()` matches against `req->uri + field_data[UF_PATH].off` for
//   `field_data[UF_PATH].len` bytes, using `strlen(reference) == len && strncmp(...)`. So for
//   `/win&FX=5`, which has no `?`, http_parser puts the whole thing in the PATH field and no exact
//   handler can match — it lands in the 404 error handler with `req->uri` intact. That is precisely
//   the mechanism api.h used (`onNotFound`), so `handle_win()` below is a transcription rather than a
//   workaround. `/win?FX=5` also reaches it, because nothing is registered at `/win` either.
// * A URI that matches but with an unregistered method raises `HTTPD_405_METHOD_NOT_ALLOWED`, not
//   404 — which is why the JSON routes are registered `HTTP_ANY` and dispatch on `req->method`
//   themselves. Registering `/json/state` as GET+POST would have answered the browser's CORS
//   preflight with a 405 and broken the GNOME extension's `fetch()`.
// * `httpd_resp_send()` sends from the caller's buffer with a Content-Length and does not copy it.
//   Content-Length matters: `daemon/src/integration/http.rs` is hand-rolled and says plainly "No
//   chunked request bodies, no keep-alive, no HTTP/2". `httpd_resp_send_chunk()` would emit chunked
//   transfer-encoding and hand it hex length lines interleaved into the JSON.
// * `httpd_register_uri_handler()` `strdup`s the URI, so the templates below may be literals.
// * `httpd_resp_send(req, NULL, 0)` is safe — the body is sent under `if (buf && buf_len)` — which is
//   what the 204 preflight relies on.
// * A custom 404 handler *replaces* the built-in error response; nothing is sent after it, and
//   returning ESP_OK keeps the socket open. That is what lets /win answer 200 from inside it.
//
// ── What was and was not verified ─────────────────────────────────────────────────────────────────
//
// **Not built into the firmware.** `idf.py build` was deliberately not run — the build directory is
// shared and in use. Two checks stand in for it:
//
// 1. `riscv32-esp-elf-gcc -fsyntax-only -Wall -Wextra` with the exact flags, include paths and
//    `sdkconfig.h` this project uses (lifted from `build/compile_commands.json`). Clean, no warnings.
//    That covers the real ESP-IDF and cJSON headers; it does not cover linking.
// 2. A host harness that compiles this file against stub `esp_*`/`httpd_*` headers, the real cJSON
//    source and a fake state module, then compares each document against the byte-exact text api.h
//    would have produced. /json/state, /json/info, /api/status, /json/pal and the /win XML are
//    asserted verbatim; the merge rules, the `"on":"t"` toggle, the seg-id filter, RGBW tolerance,
//    the 400/413/depth rejections and both /win separator forms are asserted behaviourally. The page
//    was dumped and diffed against `webpage.h` — identical but for one trailing newline.
//
// What neither check can reach: the actual `httpd_start()` heap draw on the C3, behaviour under
// concurrent sockets, and whether 8192 B of stack is in fact enough once lwIP's `send()` is real.
//
// ── Two mismatches found on the way, reported rather than fixed ───────────────────────────────────
//
// 1. `daemon/src/integration/http.rs` says "WLED's legacy `/win&A=128` form would have needed no POST
//    at all, but Orbit Node does not implement it". api.h **does** implement `A=`, and so does this
//    file. The daemon's comment is stale; its brightness path could be a GET. Not changed here.
// 2. `daemon/src/integration/light.rs` says "`/json/eff` would give the authoritative list, and on
//    this device it times out". `/json/eff` is real and answers here — the timeouts it is describing
//    were WLED's async server under realtime load, not this one. Also not changed here.

#include "orbit_http.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "esp_err.h"
#include "esp_http_server.h"
#include "esp_idf_version.h"
#include "esp_log.h"
#include "esp_mac.h"
#include "esp_system.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "lwip/sockets.h"

#include "cJSON.h"

#include "orbit_effects.h"
#include "orbit_realtime.h"
#include "orbit_state.h"

static const char *TAG = "orbit_http";

static httpd_handle_t s_server = NULL;

/// Every response is assembled in one array of this size on the httpd task's stack.
///
/// Sized off the largest document, which is `/json` (state + info + effects + palettes in one
/// object). Counted rather than guessed: state ~340 B, info ~420 B, the 103-entry effect list 817 B,
/// the 13-entry palette list 129 B, wrapper 41 B — 1747 B. 2560 leaves ~800 B of margin for a long
/// SSID-free but IPv4-and-MAC-bearing info block and for the effect table growing.
///
/// An overflow is never truncated silently: `sb_t.overflow` latches and the handler answers 500.
#define ORBIT_HTTP_BUF 2560

/// The largest request body accepted, and the reason is heap rather than politeness — see the guards
/// note at the top of the file. Bodies are read into the same array the reply is built in, so this
/// only ever has to be smaller than ORBIT_HTTP_BUF.
#define ORBIT_HTTP_BODY_MAX 512

/// How deep a request body may nest before it is rejected unparsed. Five is what WLED's own state
/// object reaches.
#define ORBIT_HTTP_MAX_DEPTH 8

/// Not `HTTPD_DEFAULT_CONFIG()`'s 7. Each socket carries a 128-byte pending-data buffer inside
/// `struct sock_db`, and this device is talked to by at most three things at once (daemon, phone,
/// one browser). Three of the seven are reserved for the server's own internals in any case.
#define ORBIT_HTTP_MAX_SOCKETS 4

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Effect and palette names
//
// Lifted verbatim from `firmware/orbitnode/ORBITNODE_v0.1/effects.h`, including the id gaps and the
// "RSVD" spelling that fills them. They live here because nothing else in `firmware/orbitmatter/`
// owns them yet; when the effect engine is ported they should move to it and this file should include
// its header instead. Two copies of a list that must agree with `daemon/src/integration/light.rs`'s
// `WLED_EFFECTS` table is exactly the sort of duplication that rots.
//
// "RSVD" is WLED's own spelling for a reserved slot, so a WLED user's dropdown shows something they
// already read as "not a real effect" rather than a blank or a plausible-looking name that does
// nothing. The built-in page and the phone app both rely on list *index* meaning effect *id*, which
// is why the gaps are filled rather than skipped.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

// The effect and palette tables used to be duplicated here. They now come from `orbit_effects.h`,
// which owns them alongside the code that renders them — the two cannot drift apart if there is only
// one of them. `ORBIT_FX_COUNT` and `ORBIT_PALETTE_COUNT` change from macros to `extern const uint8_t`
// in the process; every use site below is a runtime expression, so nothing else here changes.

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// The built-in control page
//
// A **verbatim transcription** of the HTML inside `firmware/orbitnode/ORBITNODE_v0.1/webpage.h`, with
// C escaping applied and nothing else changed. It is here rather than `#include`d because that file
// is an Arduino header: it pulls in `<Arduino.h>` for `PROGMEM` and holds the page in a C++11 raw
// string literal, neither of which exists in C. Regenerate this block if that file changes; the two
// are meant to stay identical.
//
// ## Why there is a web UI at all
//
// `docs/PROJECT_PLAN.md` §9a.1 counted it as a cost of the whole exercise: "Replacing WLED loses its
// mature effects engine, web UI, and OTA update path. That is real work to re-earn, not a free swap."
// This is not WLED's UI and does not try to be. It exists so the device is diagnosable and
// controllable from a browser with nothing else running — no daemon, no phone app, no orbitctl. That
// is the state you are in at 1am when something has gone wrong, and it is exactly when a UI is worth
// having.
//
// It is built out of the same endpoints every other client uses rather than private ones. If this
// page can set an effect, so can the phone app, and a bug is visible in both rather than hiding in
// one. Concretely it fetches `/json` once at load and polls `/api/status` every 1.5 s, and it reads
// `state`, `info.product`, `info.orbit`, `info.leds.count`, `info.ip`, `effects`, `palettes`,
// `realtime.*`, `leds.*`, `effect.name` and `audio.mic` — so those are not decoration.
//
// 6334 bytes, in `.rodata`, and verified byte-identical to the original (plus one trailing newline)
// by dumping the literal and diffing it against `webpage.h`. It costs flash, not heap:
// `httpd_resp_send()` sends straight from here without copying.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static const char ORBIT_NODE_PAGE[] =
    "<!doctype html>\n"
    "<meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n"
    "<title>Orbit Node</title>\n"
    "<style>\n"
    ":root{color-scheme:dark light}\n"
    "body{font:15px/1.5 system-ui,sans-serif;margin:0;padding:18px;max-width:640px;margin-inline:auto;\n"
    " background:#14161a;color:#e8eaed}\n"
    "h1{font-size:19px;margin:0 0 4px}\n"
    ".sub{color:#9aa0a6;font-size:13px;margin-bottom:16px}\n"
    ".card{background:#1e2126;border:1px solid #2c3036;border-radius:10px;padding:14px;margin-bottom:12px}\n"
    ".row{display:flex;align-items:center;gap:10px;flex-wrap:wrap}\n"
    "label{font-size:13px;color:#9aa0a6;min-width:78px}\n"
    "input[type=range]{flex:1;min-width:150px}\n"
    "button{background:#2c3036;color:#e8eaed;border:1px solid #3a3f47;border-radius:7px;\n"
    " padding:7px 12px;font:inherit;cursor:pointer}\n"
    "button:hover{background:#363b42}\n"
    "button.on{background:#2f6feb;border-color:#2f6feb}\n"
    "select{background:#2c3036;color:#e8eaed;border:1px solid #3a3f47;border-radius:7px;padding:6px;font:inherit;flex:1}\n"
    ".sw{display:flex;flex-wrap:wrap;gap:7px;margin-top:4px}\n"
    ".sw i{width:30px;height:30px;border-radius:50%;cursor:pointer;border:2px solid #3a3f47;display:block}\n"
    ".live{font-size:13px;padding:9px 11px;border-radius:8px;background:#22262c;border:1px solid #2c3036}\n"
    ".live b{color:#7fd18b}\n"
    ".warn{border-color:#8a5a1a;background:#2a2117}\n"
    ".warn b{color:#e8b339}\n"
    "code{color:#9aa0a6;font-size:12px}\n"
    "</style>\n"
    "<h1>Orbit Node</h1>\n"
    "<div class=\"sub\" id=\"sub\">connecting…</div>\n"
    "\n"
    "<div class=\"live\" id=\"live\">…</div>\n"
    "\n"
    "<div class=\"card\">\n"
    "  <div class=\"row\">\n"
    "    <button id=\"pow\">Power</button>\n"
    "    <label for=\"bri\">Brightness</label>\n"
    "    <input type=\"range\" id=\"bri\" min=\"1\" max=\"255\">\n"
    "    <span id=\"brival\" code>—</span>\n"
    "  </div>\n"
    "</div>\n"
    "\n"
    "<div class=\"card\">\n"
    "  <label>Colour</label>\n"
    "  <div class=\"sw\" id=\"sw\"></div>\n"
    "</div>\n"
    "\n"
    "<div class=\"card\">\n"
    "  <div class=\"row\"><label for=\"fx\">Effect</label><select id=\"fx\"></select></div>\n"
    "  <div class=\"row\" style=\"margin-top:9px\"><label for=\"pal\">Palette</label><select id=\"pal\"></select></div>\n"
    "  <div class=\"row\" style=\"margin-top:9px\"><label for=\"sx\">Speed</label><input type=\"range\" id=\"sx\" min=\"0\" max=\"255\"></div>\n"
    "  <div class=\"row\" style=\"margin-top:9px\"><label for=\"ix\">Intensity</label><input type=\"range\" id=\"ix\" min=\"0\" max=\"255\"></div>\n"
    "</div>\n"
    "\n"
    "<div class=\"card\">\n"
    "  <div class=\"row\">\n"
    "    <label for=\"lor\">Live override</label>\n"
    "    <select id=\"lor\">\n"
    "      <option value=\"0\">0 — streaming wins</option>\n"
    "      <option value=\"1\">1 — ignore until stream stops</option>\n"
    "      <option value=\"2\">2 — ignore until reboot</option>\n"
    "    </select>\n"
    "  </div>\n"
    "  <div class=\"sub\" style=\"margin:8px 0 0\">Set 1 to take the strip back while the laptop is streaming ambient colour.</div>\n"
    "</div>\n"
    "\n"
    "<script>\n"
    "// The same twelve swatches as the phone app and the physical button, so all three agree.\n"
    "const SW=[[\"Warm\",\"#ffa000\"],[\"White\",\"#ffffff\"],[\"Red\",\"#ff0000\"],[\"Orange\",\"#ff5000\"],\n"
    "[\"Yellow\",\"#ffff00\"],[\"Gold\",\"#ffc828\"],[\"Lime\",\"#b4ff00\"],[\"Green\",\"#00ff3c\"],\n"
    "[\"Cyan\",\"#00c8ff\"],[\"Blue\",\"#003cff\"],[\"Purple\",\"#aa00ff\"],[\"Pink\",\"#ff0082\"]];\n"
    "\n"
    "let st={}, busy=false;\n"
    "\n"
    "const post=async o=>{\n"
    "  busy=true;\n"
    "  try{ st=await (await fetch('/json/state',{method:'POST',headers:{'Content-Type':'application/json'},\n"
    "        body:JSON.stringify(o)})).json(); paint(); }\n"
    "  finally{ busy=false; }\n"
    "};\n"
    "\n"
    "// Effect and palette names come from the device, never from a list baked into this page —\n"
    "// the same reason the phone app fetches them: a firmware update must not desync the lists.\n"
    "const boot=async()=>{\n"
    "  const all=await (await fetch('/json')).json();\n"
    "  st=all.state;\n"
    "  fill('fx',all.effects); fill('pal',all.palettes);\n"
    "  document.getElementById('sub').textContent=\n"
    "    all.info.product+' '+all.info.orbit+' · '+all.info.leds.count+' LEDs · '+all.info.ip;\n"
    "  SW.forEach(([n,c])=>{\n"
    "    const i=document.createElement('i');\n"
    "    i.style.background=c; i.title=n;\n"
    "    i.onclick=()=>{const m=c.match(/\\w\\w/g).map(x=>parseInt(x,16));\n"
    "      post({on:true,seg:[{id:0,col:[m]}]});};\n"
    "    document.getElementById('sw').appendChild(i);\n"
    "  });\n"
    "  paint(); setInterval(tick,1500);\n"
    "};\n"
    "\n"
    "// \"RSVD\" slots are real entries in the device's list (index == effect id), so they are shown\n"
    "// as disabled rather than removed — removing them would make the index stop meaning the id.\n"
    "const fill=(id,names)=>{\n"
    "  const s=document.getElementById(id);\n"
    "  names.forEach((n,i)=>{\n"
    "    if(n==='RSVD') return;\n"
    "    const o=document.createElement('option'); o.value=i; o.textContent=i+' · '+n; s.appendChild(o);\n"
    "  });\n"
    "  s.onchange=()=>post({seg:[{id:0,[id]:+s.value}]});\n"
    "};\n"
    "\n"
    "const paint=()=>{\n"
    "  document.getElementById('pow').className=st.on?'on':'';\n"
    "  document.getElementById('bri').value=st.bri;\n"
    "  document.getElementById('brival').textContent=st.bri;\n"
    "  const g=st.seg&&st.seg[0]||{};\n"
    "  document.getElementById('fx').value=g.fx;\n"
    "  document.getElementById('pal').value=g.pal;\n"
    "  document.getElementById('sx').value=g.sx;\n"
    "  document.getElementById('ix').value=g.ix;\n"
    "  document.getElementById('lor').value=st.lor;\n"
    "};\n"
    "\n"
    "const tick=async()=>{\n"
    "  if(busy) return;\n"
    "  const s=await (await fetch('/api/status')).json();\n"
    "  const el=document.getElementById('live');\n"
    "  const rt=s.realtime;\n"
    "  if(rt.overridden>0&&rt.lor!==0)\n"
    "    el.innerHTML='<b>Ignoring '+rt.source+'</b> — live override is '+rt.lor+\n"
    "      ', so '+rt.overridden+' frames were received and deliberately not shown.', el.className='live warn';\n"
    "  else if(rt.holding)\n"
    "    el.innerHTML='<b>Streaming</b> from '+rt.source+' — '+rt.frames+' frames.', el.className='live';\n"
    "  else\n"
    "    el.innerHTML='<b>Standalone</b> — effect '+s.effect.name+\n"
    "      (s.audio.mic?', mic ready':', no mic')+'. '+rt.frames+' frames since boot.', el.className='live';\n"
    "  if(s.leds.on&&s.leds.effective_brightness===0)\n"
    "    el.innerHTML+=' Brightness is 0, so nothing will be visible.';\n"
    "  st.on=s.leds.on; st.bri=s.leds.brightness; st.lor=rt.lor; paint();\n"
    "};\n"
    "\n"
    "document.getElementById('pow').onclick=()=>post({on:!st.on});\n"
    "document.getElementById('bri').oninput=e=>{document.getElementById('brival').textContent=e.target.value};\n"
    "document.getElementById('bri').onchange=e=>post({bri:+e.target.value});\n"
    "document.getElementById('sx').onchange=e=>post({seg:[{id:0,sx:+e.target.value}]});\n"
    "document.getElementById('ix').onchange=e=>post({seg:[{id:0,ix:+e.target.value}]});\n"
    "document.getElementById('lor').onchange=e=>post({lor:+e.target.value});\n"
    "boot();\n"
    "</script>\n"
    "\n";

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// sb — the output writer
//
// An append-only cursor over a caller-supplied array. Every write checks the remaining space and sets
// `overflow` instead of writing short, so a document that does not fit is *detectably* wrong rather
// than a truncated JSON body that some client will half-parse.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

typedef struct {
    char *buf;
    size_t cap;   ///< usable bytes, excluding the terminator
    size_t len;
    bool overflow;
} sb_t;

static void sb_init(sb_t *sb, char *buf, size_t size)
{
    sb->buf = buf;
    sb->cap = size - 1;
    sb->len = 0;
    sb->overflow = false;
    buf[0] = '\0';
}

static void sb_raw(sb_t *sb, const char *s, size_t n)
{
    if (sb->overflow) return;
    if (sb->len + n > sb->cap) {
        sb->overflow = true;
        return;
    }
    memcpy(sb->buf + sb->len, s, n);
    sb->len += n;
    sb->buf[sb->len] = '\0';
}

static void sb_str(sb_t *sb, const char *s)
{
    sb_raw(sb, s, strlen(s));
}

static void sb_ch(sb_t *sb, char c)
{
    sb_raw(sb, &c, 1);
}

static void sb_u32(sb_t *sb, uint32_t v)
{
    char tmp[11];
    int n = snprintf(tmp, sizeof(tmp), "%lu", (unsigned long)v);
    if (n > 0) sb_raw(sb, tmp, (size_t)n);
}

static void sb_i32(sb_t *sb, int32_t v)
{
    char tmp[12];
    int n = snprintf(tmp, sizeof(tmp), "%ld", (long)v);
    if (n > 0) sb_raw(sb, tmp, (size_t)n);
}

static void sb_bool(sb_t *sb, bool v)
{
    sb_str(sb, v ? "true" : "false");
}

/// A JSON string, quoted and escaped.
///
/// Escaping matters for exactly one field in practice — `lm`, which carries a protocol name supplied
/// by whoever is streaming — but it costs nothing to be right everywhere, and an unescaped quote in
/// `/json/info` would break the phone app's parse of the *whole* document rather than one field.
/// Control characters go out as `\u00XX` because that is the only form JSON allows for them.
static void sb_qstr(sb_t *sb, const char *s)
{
    sb_ch(sb, '"');
    if (s != NULL) {
        for (; *s != '\0'; s++) {
            unsigned char c = (unsigned char)*s;
            switch (c) {
            case '"':  sb_str(sb, "\\\""); break;
            case '\\': sb_str(sb, "\\\\"); break;
            case '\n': sb_str(sb, "\\n");  break;
            case '\r': sb_str(sb, "\\r");  break;
            case '\t': sb_str(sb, "\\t");  break;
            default:
                if (c < 0x20) {
                    char esc[7];
                    snprintf(esc, sizeof(esc), "\\u%04x", c);
                    sb_str(sb, esc);
                } else {
                    sb_ch(sb, (char)c);
                }
            }
        }
    }
    sb_ch(sb, '"');
}

static void sb_rgb(sb_t *sb, orbit_rgb_t c)
{
    sb_ch(sb, '[');
    sb_u32(sb, c.r);
    sb_ch(sb, ',');
    sb_u32(sb, c.g);
    sb_ch(sb, ',');
    sb_u32(sb, c.b);
    sb_ch(sb, ']');
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Request-body guards
//
// Everything a client sends is parsed by cJSON. These two functions are what stands in front of it;
// see the guards note at the top of the file for the numbers and why they are where they are.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// True when `body` nests no deeper than `max_depth` brackets.
///
/// Iterative, and string-aware so a `[` inside a string does not count towards the depth. This exists
/// because cJSON's parser recurses once per nesting level while this project's CJSON_NESTING_LIMIT is
/// 1000 — two orders of magnitude more stack than the httpd task has, and not a setting this port may
/// change.
///
/// Unbalanced closers are not an error here. A body like `]]]]{"on":true}` is malformed and cJSON
/// will say so a moment later; this function's only job is to bound the *depth* before cJSON walks
/// it, so it lets `depth` go negative rather than pretending to validate.
static bool json_depth_ok(const char *body, size_t len, int max_depth)
{
    int depth = 0;
    bool in_string = false;

    for (size_t i = 0; i < len; i++) {
        const char c = body[i];
        if (in_string) {
            if (c == '\\') i++;              // skip whatever is escaped, including a quote
            else if (c == '"') in_string = false;
            continue;
        }
        switch (c) {
        case '"':
            in_string = true;
            break;
        case '[':
        case '{':
            if (++depth > max_depth) return false;
            break;
        case ']':
        case '}':
            depth--;
            break;
        default:
            break;
        }
    }
    return true;
}

static uint8_t clamp_u8(long v)
{
    if (v < 0) return 0;
    if (v > 255) return 255;
    return (uint8_t)v;
}

/// Clamp a cJSON number to 0..`hi`.
///
/// `valuedouble`, not `valueint`: cJSON's header calls writing `valueint` deprecated and its parser
/// saturates it at INT_MAX, so `{"bri":1e9}` would arrive as 2147483647 and then be clamped anyway —
/// but `{"bri":1e19}` would arrive as whatever the saturation produced. Reading the double clamps the
/// value the client actually sent. Infinity compares greater than `hi` and lands on `hi`; NaN cannot
/// occur, because cJSON's number grammar has no spelling for it.
static uint8_t clamp_json(double d, uint8_t hi)
{
    if (!(d > 0)) return 0;          // also catches the NaN that cannot happen
    if (d >= (double)hi) return hi;
    return (uint8_t)d;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Environment readings
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static uint32_t now_ms(void)
{
    return (uint32_t)(esp_timer_get_time() / 1000);
}

/// Reset reason as a word rather than a number.
///
/// Carried over from api.h and it earned its place there: a brownout and a watchdog reset look
/// identical from the outside, and on this board a brownout is a *likely* fault — 99 LEDs can ask for
/// more than the supply gives. Reading "BROWNOUT" instead of "3" is the difference between suspecting
/// the power supply and suspecting the firmware.
///
/// IDF v6.0.2 added USB, JTAG, EFUSE, PWR_GLITCH and CPU_LOCKUP to the enum since the Arduino version
/// was written; they are named here rather than falling into "UNKNOWN", because a CPU lockup reported
/// as "UNKNOWN" is the same lost afternoon this function exists to prevent.
static const char *reset_reason_name(void)
{
    switch (esp_reset_reason()) {
    case ESP_RST_POWERON:    return "POWERON";
    case ESP_RST_EXT:        return "EXTERNAL";
    case ESP_RST_SW:         return "SOFTWARE";
    case ESP_RST_PANIC:      return "PANIC";
    case ESP_RST_INT_WDT:    return "INT_WDT";
    case ESP_RST_TASK_WDT:   return "TASK_WDT";
    case ESP_RST_WDT:        return "WDT";
    case ESP_RST_DEEPSLEEP:  return "DEEPSLEEP";
    case ESP_RST_BROWNOUT:   return "BROWNOUT";
    case ESP_RST_SDIO:       return "SDIO";
    case ESP_RST_USB:        return "USB";
    case ESP_RST_JTAG:       return "JTAG";
    case ESP_RST_EFUSE:      return "EFUSE";
    case ESP_RST_PWR_GLITCH: return "PWR_GLITCH";
    case ESP_RST_CPU_LOCKUP: return "CPU_LOCKUP";
    default:                 return "UNKNOWN";
    }
}

/// The address this request arrived on, dotted quad, into `out`.
///
/// `getsockname()` rather than the station netif's IP, deliberately: it needs no `esp_netif` handle
/// name to be right (Matter's netif keys are not ours to assume), it is the address the client
/// actually reached, and on a Wi-Fi-only node it is the same answer `WiFi.localIP()` gave. Empty
/// string if the socket is not IPv4 — the field then reads as "unknown" rather than as a lie.
static void local_ip(httpd_req_t *req, char *out, size_t n)
{
    out[0] = '\0';
    struct sockaddr_storage ss;
    socklen_t len = sizeof(ss);
    int fd = httpd_req_to_sockfd(req);
    if (fd < 0) return;
    if (getsockname(fd, (struct sockaddr *)&ss, &len) != 0) return;
    if (ss.ss_family != AF_INET) return;
    const struct sockaddr_in *sin = (const struct sockaddr_in *)&ss;
    uint32_t a = sin->sin_addr.s_addr;   // network byte order; low byte is the first octet
    snprintf(out, n, "%u.%u.%u.%u",
             (unsigned)(a & 0xFF), (unsigned)((a >> 8) & 0xFF),
             (unsigned)((a >> 16) & 0xFF), (unsigned)((a >> 24) & 0xFF));
}

/// `orbit_realtime_t.source_ip` as a dotted quad, or "" when nothing is streaming.
///
/// **Byte order is an assumption, and this is the only place it is made.** `orbit_state.h` says
/// "Dotted quad of whoever is streaming" without saying which end is which, so this reads it the way
/// lwIP stores an `esp_ip4_addr_t` — first octet in the low byte. Whoever writes the field from the
/// UDP listener must store `esp_ip4_addr_t.addr` unmodified, or the reported source will come out
/// reversed. Reversed is at least obviously wrong on sight, which is why this is not worth a
/// conversion nobody can test yet.
static void source_ip_str(uint32_t ip, char *out, size_t n)
{
    if (ip == 0) {
        out[0] = '\0';
        return;
    }
    snprintf(out, n, "%u.%u.%u.%u",
             (unsigned)(ip & 0xFF), (unsigned)((ip >> 8) & 0xFF),
             (unsigned)((ip >> 16) & 0xFF), (unsigned)((ip >> 24) & 0xFF));
}

static void mac_str(char *out, size_t n)
{
    uint8_t mac[6] = { 0 };
    if (esp_read_mac(mac, ESP_MAC_WIFI_STA) != ESP_OK) {
        out[0] = '\0';
        return;
    }
    // Upper case with colons, matching Arduino's `WiFi.macAddress()` byte for byte.
    snprintf(out, n, "%02X:%02X:%02X:%02X:%02X:%02X",
             mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
}

/// Station RSSI, and whether we are associated at all. `esp_wifi_sta_get_ap_info()` answers both in
/// one call and returns non-OK when there is no association, which is the same fact
/// `WiFi.status() == WL_CONNECTED` reported.
///
/// `wifi_ap_record_t` is ~370 bytes and it is taken here, in a leaf function, rather than in the
/// /api/status handler that already holds ORBIT_HTTP_BUF — so the two never coexist for longer than
/// this call.
static bool wifi_rssi(int *rssi_out)
{
    wifi_ap_record_t ap;
    if (esp_wifi_sta_get_ap_info(&ap) != ESP_OK) return false;
    *rssi_out = ap.rssi;
    return true;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Document builders
//
// Field order and spelling are byte-identical to api.h. Do not tidy them.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static void build_state(sb_t *sb)
{
    const orbit_node_state_t st = orbit_state_get();
    const bool live = orbit_realtime_holds(now_ms());

    sb_str(sb, "{\"on\":");
    sb_bool(sb, st.on);
    sb_str(sb, ",\"bri\":");
    sb_u32(sb, st.bri);
    sb_str(sb, ",\"transition\":7,\"ps\":-1,\"pl\":-1,\"lor\":");
    sb_u32(sb, st.lor);
    sb_str(sb, ",\"mainseg\":0");
    // `live` is in /json/state as well as /json/info, which stock WLED does not do.
    // `daemon/src/integration/wled.rs::status()` reads `v["live"]` out of the *state* document, and on
    // real WLED that read simply returns None. Five bytes turns a permanently-absent field into a
    // working one.
    sb_str(sb, ",\"live\":");
    sb_bool(sb, live);
    sb_str(sb, ",\"seg\":[{\"id\":0,\"start\":0,\"stop\":");
    // The pixel count the daemon actually reads. WLED's `stop` is exclusive, so for a 99-LED strip
    // this is 99 — which is what wled.rs expects: it filters `stop` to 1..=4096 and uses it directly
    // as the count. Absent, it silently falls back to DEFAULT_LEDS.
    sb_u32(sb, ORBIT_LED_COUNT);
    sb_str(sb, ",\"len\":");
    sb_u32(sb, ORBIT_LED_COUNT);
    sb_str(sb, ",\"grp\":1,\"spc\":0,\"of\":0,\"on\":true,\"frz\":false,\"bri\":255,\"cct\":127,\"col\":[");
    sb_rgb(sb, st.col);
    sb_ch(sb, ',');
    sb_rgb(sb, st.col2);
    sb_str(sb, ",[0,0,0]],\"fx\":");
    sb_u32(sb, st.fx);
    sb_str(sb, ",\"sx\":");
    sb_u32(sb, st.sx);
    sb_str(sb, ",\"ix\":");
    sb_u32(sb, st.ix);
    sb_str(sb, ",\"pal\":");
    sb_u32(sb, st.pal);
    sb_str(sb, ",\"sel\":true,\"rev\":false,\"mi\":false}]}");
}

static void build_info(sb_t *sb, httpd_req_t *req)
{
    const uint32_t now = now_ms();
    const bool live = orbit_realtime_holds(now);
    const orbit_realtime_t rt = orbit_realtime_get();

    char ip[16];
    char mac[18];
    char src[16];
    local_ip(req, ip, sizeof(ip));
    mac_str(mac, sizeof(mac));
    source_ip_str(rt.source_ip, src, sizeof(src));

    sb_str(sb, "{\"ver\":\"" ORBIT_WLED_COMPAT_VERSION "\",\"vid\":2508200,\"leds\":{\"count\":");
    sb_u32(sb, ORBIT_LED_COUNT);
    sb_str(sb, ",\"rgbw\":false,\"wv\":0,\"maxpwr\":");
    sb_u32(sb, ORBIT_LED_MILLIAMPS_BUDGET);
    sb_str(sb, ",\"maxseg\":1},\"name\":\"" ORBIT_NODE_NAME "\",\"udpport\":");
    sb_u32(sb, ORBIT_REALTIME_PORT);
    sb_str(sb, ",\"live\":");
    sb_bool(sb, live);
    // `lm` and `lip` are what wled.rs prints back on a successful self-test: "The strip confirms it:
    // live=true via {lm}, source {lip}." Empty strings while nothing is streaming, matching WLED.
    sb_str(sb, ",\"lm\":");
    sb_qstr(sb, live ? rt.proto_name : "");
    sb_str(sb, ",\"lip\":");
    sb_qstr(sb, live ? src : "");
    sb_str(sb, ",\"ws\":-1,\"fxcount\":");
    // The number of *real* effects, not FX_MAX_ID + 1. api.h emitted EFFECT_COUNT here while
    // /json/eff emits FX_MAX_ID + 1 entries including the RSVD filler, and the two genuinely differ
    // (30 versus 103). Preserved as-is: it is WLED's own inconsistency and a client that trusted
    // fxcount to size the list would already be wrong against WLED.
    sb_u32(sb, ORBIT_FX_COUNT);
    sb_str(sb, ",\"palcount\":");
    sb_u32(sb, ORBIT_PALETTE_COUNT);
    sb_str(sb, ",\"arch\":\"esp32c3\",\"core\":");
    sb_qstr(sb, esp_get_idf_version());
    sb_str(sb, ",\"freeheap\":");
    sb_u32(sb, esp_get_free_heap_size());
    sb_str(sb, ",\"uptime\":");
    sb_u32(sb, now / 1000);
    sb_str(sb, ",\"ip\":");
    sb_qstr(sb, ip);
    sb_str(sb, ",\"mac\":");
    sb_qstr(sb, mac);
    // `brand`, `product` and `orbit` are where the truth lives. `ver` above claims a WLED version so
    // that clients parsing it keep working; anything that wants to know what it is really talking to
    // reads these.
    sb_str(sb, ",\"brand\":\"Orbit\",\"product\":\"" ORBIT_NODE_NAME
               "\",\"orbit\":\"" ORBIT_NODE_VERSION "\"}");
}

static void build_effects(sb_t *sb)
{
    sb_ch(sb, '[');
    for (uint16_t id = 0; id <= ORBIT_FX_MAX_ID; id++) {
        if (id) sb_ch(sb, ',');
        sb_qstr(sb, orbit_fx_name((uint8_t)id));
    }
    sb_ch(sb, ']');
}

static void build_palettes(sb_t *sb)
{
    sb_ch(sb, '[');
    for (uint8_t id = 0; id < ORBIT_PALETTE_COUNT; id++) {
        if (id) sb_ch(sb, ',');
        sb_qstr(sb, ORBIT_PALETTES[id]);
    }
    sb_ch(sb, ']');
}

/// Orbit-native status. Not a WLED endpoint — it is the shape the ESP8266 already exposes at
/// `/api/status`, which `daemon/src/integration/esp.rs` describes as reporting "clock, uptime, heap,
/// rssi, stagger, boot count, reset reason, queue depth and a log ring". Two boards on one bench
/// answering the same question in the same shape is worth the duplication.
///
/// The built-in page at `/` polls this every 1.5 s and reads `realtime.*`, `leds.*`, `effect.name`
/// and `audio.mic` out of it, so those keys are load-bearing.
static void build_status(sb_t *sb, httpd_req_t *req)
{
    const uint32_t now = now_ms();
    const orbit_node_state_t st = orbit_state_get();
    const orbit_realtime_t rt = orbit_realtime_get();
    const bool live = orbit_realtime_holds(now);

    char ip[16];
    char src[16];
    local_ip(req, ip, sizeof(ip));
    source_ip_str(rt.source_ip, src, sizeof(src));

    int rssi = 0;
    const bool connected = wifi_rssi(&rssi);

    sb_str(sb, "{\"product\":\"" ORBIT_NODE_NAME "\",\"version\":\"" ORBIT_NODE_VERSION
               "\",\"uptime_s\":");
    sb_u32(sb, now / 1000);
    sb_str(sb, ",\"boots\":");
    sb_u32(sb, orbit_boot_count());
    sb_str(sb, ",\"reset_reason\":");
    sb_qstr(sb, reset_reason_name());
    sb_str(sb, ",\"heap_free\":");
    sb_u32(sb, esp_get_free_heap_size());
    sb_str(sb, ",\"heap_min\":");
    sb_u32(sb, esp_get_minimum_free_heap_size());
    sb_str(sb, ",\"wifi\":{\"connected\":");
    sb_bool(sb, connected);
    sb_str(sb, ",\"rssi\":");
    // Signed, and it matters. api.h needed a cast here because Arduino's String would have resolved
    // int8_t to concat(char) and emitted the *character* with code point -76 — a stray byte in the
    // JSON. Different language, same field, so the note stays.
    if (connected) sb_i32(sb, rssi); else sb_str(sb, "null");
    sb_str(sb, ",\"ip\":");
    sb_qstr(sb, ip);
    sb_str(sb, "},\"leds\":{\"count\":");
    sb_u32(sb, ORBIT_LED_COUNT);
    // `fps` is the renderer's and the renderer is not in `orbit_state.h`. `null`, not 0 — see the note
    // at the top of the file about plausible zeros.
    sb_str(sb, ",\"fps\":null,\"brightness\":");
    sb_u32(sb, st.bri);
    sb_str(sb, ",\"on\":");
    sb_bool(sb, st.on);
    sb_str(sb, ",\"effective_brightness\":");
    // api.h's `effectiveBrightness()` also let a sparkle transition in progress hold the brightness
    // up so the off-dissolve was visible. That transition is the renderer's now, so this is the plain
    // form. A client polling during a dissolve will see 0 slightly early; nothing reads it but the
    // built-in page, which uses it only to say "brightness is 0, nothing will be visible".
    sb_u32(sb, st.on ? st.bri : 0);
    sb_str(sb, "},\"realtime\":{\"listening\":");
    // Was `null` while the listener had no accessor. It has one now, so this reports the real thing:
    // whether the UDP socket is actually bound. Worth having truthfully — "the daemon is streaming and
    // nothing is happening" is answered very differently depending on this bit.
    sb_str(sb, orbit_realtime_listening() ? "true" : "false");
    sb_str(sb, ",\"port\":");
    sb_u32(sb, ORBIT_REALTIME_PORT);
    sb_str(sb, ",\"holding\":");
    sb_bool(sb, live);
    sb_str(sb, ",\"source\":");
    sb_qstr(sb, rt.active ? src : "");
    sb_str(sb, ",\"frames\":");
    sb_u32(sb, rt.frames);
    sb_str(sb, ",\"dropped\":");
    sb_u32(sb, rt.frames_dropped);
    // The field that explains the worst state this firmware can be in: frames arriving, understood,
    // and deliberately ignored because `lor` is non-zero. "Accepted, stored, and invisible — worse
    // than failing, because it looks like it worked."
    sb_str(sb, ",\"overridden\":");
    sb_u32(sb, rt.frames_overridden);
    sb_str(sb, ",\"lor\":");
    sb_u32(sb, st.lor);
    // Audio is *gone*, not unknown: `orbit_state.h` drops `audio.h` and the MIC_* configuration, and
    // voice was halted on 2026-08-31. So these are false and 0 rather than null. The key survives
    // because the built-in page reads `s.audio.mic` to print "no mic", which is now simply correct.
    sb_str(sb, "},\"audio\":{\"mic\":false,\"level\":0,\"streaming\":false,\"sent_bytes\":0,"
               "\"dropped_samples\":0,\"tcp_connected\":false,\"stream_gain_q8\":0},\"effect\":{\"id\":");
    sb_u32(sb, st.fx);
    sb_str(sb, ",\"name\":");
    sb_qstr(sb, orbit_fx_name(st.fx));
    sb_str(sb, "}}");
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// State mutation
//
// Parsed first, applied second. `orbit_state_modify()`'s callback runs with the lock held and
// `orbit_state.h` is explicit that it must not block and must not call back into the module — so
// nothing below the parse touches JSON, the network, or the log.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

typedef struct {
    bool set_on;
    bool on;
    bool toggle_on;      ///< WLED's `"on":"t"` and `/win&T=2`

    bool set_bri;
    uint8_t bri;
    /// api.h applies "a non-zero brightness with no explicit `on` means switch on" in the JSON path
    /// **and not** in the `/win&A=` path. That asymmetry is preserved rather than tidied: the JSON
    /// rule exists because the app's slider posts `{"bri":N}` alone and would otherwise look dead
    /// while the strip is off, and `/win` has its own `T=` for power.
    bool bri_implies_on;

    bool set_lor;
    uint8_t lor;

    bool set_fx;
    uint8_t fx;
    bool set_sx;
    uint8_t sx;
    bool set_ix;
    uint8_t ix;
    bool set_pal;
    uint8_t pal;

    bool set_col;
    orbit_rgb_t col;
    bool set_col2;
    orbit_rgb_t col2;
} state_patch_t;

static void apply_patch(orbit_node_state_t *st, void *ctx)
{
    const state_patch_t *p = (const state_patch_t *)ctx;

    if (p->set_on) st->on = p->toggle_on ? !st->on : p->on;
    if (p->set_bri) {
        st->bri = p->bri;
        // An explicit `on` in the same object always wins, hence the `!p->set_on` guard.
        if (p->bri_implies_on && st->bri > 0 && !p->set_on) st->on = true;
    }
    if (p->set_lor)  st->lor  = p->lor;
    if (p->set_fx)   st->fx   = p->fx;
    if (p->set_sx)   st->sx   = p->sx;
    if (p->set_ix)   st->ix   = p->ix;
    if (p->set_pal)  st->pal  = p->pal;
    if (p->set_col)  st->col  = p->col;
    if (p->set_col2) st->col2 = p->col2;
}

/// One `[r,g,b]` or `[r,g,b,w]` entry. The white channel is dropped — this strip has no white
/// channel, and tolerating the four-element form mirrors what the phone app already does on the way
/// in ("Primary colour as an 0xRRGGBB triple, tolerating RGBW entries").
///
/// A missing green or blue reads as 0 rather than rejecting the whole entry, which is what api.h's
/// `CRGB(c[0] | 0, c[1] | 0, c[2] | 0)` did: ArduinoJson's `|` operator supplies the default. A
/// missing *red* is different — an entry with no first element is not a colour at all, and applying
/// black to the strip because a client sent `[]` would be a visible fault dressed up as a success.
static bool parse_rgb(const cJSON *arr, orbit_rgb_t *out)
{
    if (!cJSON_IsArray(arr)) return false;

    const cJSON *r = cJSON_GetArrayItem(arr, 0);
    if (!cJSON_IsNumber(r)) return false;
    const cJSON *g = cJSON_GetArrayItem(arr, 1);
    const cJSON *b = cJSON_GetArrayItem(arr, 2);

    out->r = clamp_json(r->valuedouble, 255);
    out->g = cJSON_IsNumber(g) ? clamp_json(g->valuedouble, 255) : 0;
    out->b = cJSON_IsNumber(b) ? clamp_json(b->valuedouble, 255) : 0;
    return true;
}

/// A numeric member of `obj`, clamped to 0..`hi`. False when it is absent or is not a number, which
/// is what makes `{"bri":null}` a no-op rather than a blackout.
static bool patch_num(const cJSON *obj, const char *key, uint8_t hi, uint8_t *out)
{
    const cJSON *v = cJSON_GetObjectItemCaseSensitive(obj, key);
    if (!cJSON_IsNumber(v)) return false;
    *out = clamp_json(v->valuedouble, hi);
    return true;
}

/// Read a partial WLED state object into `p`. False when the body will not parse, is not an object,
/// or nests deeper than this device will follow — the caller answers 400 in every one of those cases.
///
/// WLED *merges* rather than replaces and the phone app depends on it: `setEffect` posts only
/// `{"seg":[{"id":0,"fx":N}]}` and expects colour, brightness and power to survive. So absence is
/// meaningful here, and every field is guarded by its own `set_*` flag rather than by a sentinel
/// value — there is no value of `bri` that could mean "not sent".
///
/// The whole tree is freed before this returns. Nothing below holds a pointer into it: every value is
/// copied into `p` by value, which is also what lets the caller reuse the body buffer for the reply.
static bool parse_state_json(const char *body, size_t len, state_patch_t *p)
{
    memset(p, 0, sizeof(*p));

    if (!json_depth_ok(body, len, ORBIT_HTTP_MAX_DEPTH)) {
        ESP_LOGW(TAG, "rejected a body nested deeper than %d", ORBIT_HTTP_MAX_DEPTH);
        return false;
    }

    cJSON *root = cJSON_ParseWithLength(body, len);
    if (root == NULL) return false;
    if (!cJSON_IsObject(root)) {
        cJSON_Delete(root);
        return false;
    }

    const cJSON *on = cJSON_GetObjectItemCaseSensitive(root, "on");
    if (cJSON_IsBool(on)) {
        p->set_on = true;
        p->on = cJSON_IsTrue(on);
    } else if (cJSON_IsString(on) && on->valuestring != NULL && strcmp(on->valuestring, "t") == 0) {
        // WLED accepts "t" as toggle. The extension's on/off switch sends a bool, but `/win&T=2` and
        // some clients send the string, so both are handled.
        p->set_on = true;
        p->toggle_on = true;
    }

    if (patch_num(root, "bri", 255, &p->bri)) {
        p->set_bri = true;
        p->bri_implies_on = true;
    }
    if (patch_num(root, "lor", 2, &p->lor)) p->set_lor = true;

    const cJSON *segs = cJSON_GetObjectItemCaseSensitive(root, "seg");
    if (cJSON_IsArray(segs)) {
        // Single segment only. This strip is one continuous four-sided loop, so multi-segment support
        // would be untestable here — and a feature nobody can test is a feature that is broken and
        // does not know it. `id` is read and anything other than 0 is skipped rather than silently
        // applied to segment 0, which would be the confusing failure.
        const cJSON *seg = NULL;
        cJSON_ArrayForEach(seg, segs) {
            if (!cJSON_IsObject(seg)) continue;

            const cJSON *id = cJSON_GetObjectItemCaseSensitive(seg, "id");
            if (cJSON_IsNumber(id) && id->valuedouble != 0) continue;

            if (patch_num(seg, "fx",  255, &p->fx))  p->set_fx  = true;
            if (patch_num(seg, "sx",  255, &p->sx))  p->set_sx  = true;
            if (patch_num(seg, "ix",  255, &p->ix))  p->set_ix  = true;
            if (patch_num(seg, "pal", 255, &p->pal)) p->set_pal = true;

            const cJSON *cols = cJSON_GetObjectItemCaseSensitive(seg, "col");
            if (cJSON_IsArray(cols)) {
                if (parse_rgb(cJSON_GetArrayItem(cols, 0), &p->col))  p->set_col  = true;
                if (parse_rgb(cJSON_GetArrayItem(cols, 1), &p->col2)) p->set_col2 = true;
            }
        }
    }

    cJSON_Delete(root);
    return true;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Responses
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// No caching, explicitly: the phone app polls this and a cached state object is indistinguishable
/// from a strip that has stopped responding to commands.
///
/// CORS wide open, matching the ESP8266's posture. The GNOME extension fetches this from a JavaScript
/// context, and `daemon/src/integration/esp.rs` already records the security model for this network:
/// "The device has no authentication whatsoever... The daemon is therefore the auth boundary."
/// Adding a token here and nowhere else would be theatre.
static void set_common_headers(httpd_req_t *req)
{
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");
    httpd_resp_set_hdr(req, "Access-Control-Allow-Origin", "*");
}

static esp_err_t send_sb(httpd_req_t *req, sb_t *sb)
{
    if (sb->overflow) {
        // Loud, because it means a document outgrew ORBIT_HTTP_BUF and the only honest answers are a
        // 500 and a log line naming the size to raise.
        ESP_LOGE(TAG, "%s response exceeded ORBIT_HTTP_BUF (%d B) — raise it", req->uri,
                 (int)ORBIT_HTTP_BUF);
        httpd_resp_set_status(req, "500 Internal Server Error");
        httpd_resp_set_type(req, "application/json");
        set_common_headers(req);
        return httpd_resp_send(req, "{\"error\":\"response too large\"}", HTTPD_RESP_USE_STRLEN);
    }
    httpd_resp_set_type(req, "application/json");
    set_common_headers(req);
    return httpd_resp_send(req, sb->buf, (ssize_t)sb->len);
}

static esp_err_t send_json_literal(httpd_req_t *req, const char *status, const char *body)
{
    httpd_resp_set_status(req, status);
    httpd_resp_set_type(req, "application/json");
    set_common_headers(req);
    return httpd_resp_send(req, body, HTTPD_RESP_USE_STRLEN);
}

/// The CORS preflight the GNOME extension's `fetch()` sends before a POST.
static esp_err_t send_preflight(httpd_req_t *req)
{
    httpd_resp_set_status(req, "204 No Content");
    httpd_resp_set_hdr(req, "Access-Control-Allow-Origin", "*");
    httpd_resp_set_hdr(req, "Access-Control-Allow-Methods", "GET,POST,OPTIONS");
    httpd_resp_set_hdr(req, "Access-Control-Allow-Headers", "Content-Type");
    return httpd_resp_send(req, NULL, 0);
}

static esp_err_t send_405(httpd_req_t *req)
{
    return send_json_literal(req, "405 Method Not Allowed",
                             "{\"error\":\"method not allowed\"}");
}

/// Read the whole request body into `buf`. Negative on failure, having already answered the client.
///
/// `cap` is ORBIT_HTTP_BODY_MAX, not the size of `buf`. The array is bigger; the limit is about what
/// cJSON will be asked to allocate, not about what will fit. Answering 413 rather than reading and
/// then refusing means a large body is never held in RAM at all.
static int read_body(httpd_req_t *req, char *buf, size_t cap)
{
    if (req->content_len >= cap) {
        ESP_LOGW(TAG, "refused a %u-byte body (limit %u)", (unsigned)req->content_len,
                 (unsigned)cap);
        send_json_literal(req, "413 Content Too Large",
                          "{\"error\":\"body too large for this device\"}");
        return -1;
    }
    size_t got = 0;
    while (got < req->content_len) {
        int n = httpd_req_recv(req, buf + got, req->content_len - got);
        if (n == HTTPD_SOCK_ERR_TIMEOUT) continue;   // recv_wait_timeout elapsed; the client is slow
        if (n <= 0) {
            // The socket is gone or errored. Nothing useful can be sent down it, so returning
            // ESP_FAIL from the handler (which closing implies) is the right end.
            return -1;
        }
        got += (size_t)n;
    }
    buf[got] = '\0';
    return (int)got;
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Handlers
//
// Every JSON route is registered HTTP_ANY and dispatches on `req->method` itself. See the note at the
// top: registering GET and POST separately would make esp_http_server answer an OPTIONS preflight
// with 405 before any handler ran.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static esp_err_t h_root(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method != HTTP_GET) return send_405(req);

    httpd_resp_set_type(req, "text/html");
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");
    // Sent from `.rodata` in one call with a Content-Length. `httpd_resp_send()` does not copy the
    // buffer, so serving 6.3 KB of page costs no heap beyond lwIP's send window.
    return httpd_resp_send(req, ORBIT_NODE_PAGE, HTTPD_RESP_USE_STRLEN);
}

/// GET returns the state; POST applies a partial object and returns the **merged** result, which is
/// what WLED does and what `WledApi.kt`'s comment expects.
static esp_err_t h_json_state(httpd_req_t *req)
{
    char buf[ORBIT_HTTP_BUF];
    sb_t sb;

    if (req->method == HTTP_OPTIONS) return send_preflight(req);

    if (req->method == HTTP_POST || req->method == HTTP_PUT) {
        // The body is read into the same array the reply is built in, capped well below its size —
        // see ORBIT_HTTP_BODY_MAX. Reuse is safe because `parse_state_json()` copies every value it
        // wants into `patch` and frees the cJSON tree before returning, so nothing points into `buf`
        // by the time `sb_init()` overwrites byte zero.
        const int n = read_body(req, buf, ORBIT_HTTP_BODY_MAX);
        if (n < 0) return ESP_OK;

        state_patch_t patch;
        if (!parse_state_json(buf, (size_t)n, &patch)) {
            return send_json_literal(req, "400 Bad Request", "{\"error\":\"malformed JSON\"}");
        }
        orbit_state_modify(apply_patch, &patch);
    } else if (req->method != HTTP_GET) {
        return send_405(req);
    }

    sb_init(&sb, buf, sizeof(buf));
    build_state(&sb);
    return send_sb(req, &sb);
}

static esp_err_t h_json_info(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method != HTTP_GET) return send_405(req);

    char buf[ORBIT_HTTP_BUF];
    sb_t sb;
    sb_init(&sb, buf, sizeof(buf));
    build_info(&sb, req);
    return send_sb(req, &sb);
}

/// Effect and palette *names*, fetched by the phone app and the built-in page "so a firmware update
/// never desyncs the lists" — which is why these are real endpoints and not stubs.
static esp_err_t h_json_eff(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method != HTTP_GET) return send_405(req);

    char buf[ORBIT_HTTP_BUF];
    sb_t sb;
    sb_init(&sb, buf, sizeof(buf));
    build_effects(&sb);
    return send_sb(req, &sb);
}

static esp_err_t h_json_pal(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method != HTTP_GET) return send_405(req);

    char buf[ORBIT_HTTP_BUF];
    sb_t sb;
    sb_init(&sb, buf, sizeof(buf));
    build_palettes(&sb);
    return send_sb(req, &sb);
}

/// The combined document: state, info, effect names and palette names in one round trip, so the
/// built-in page loads in one request instead of four.
///
/// Assembled into one buffer and sent with a Content-Length rather than streamed in chunks.
/// Streaming would emit chunked transfer-encoding, and `daemon/src/integration/http.rs` — the
/// hand-rolled client every Orbit-side call goes through — says plainly what it does not implement:
/// "No chunked request bodies, no keep-alive, no HTTP/2". A chunked reply would come back to it with
/// hex chunk-size lines interleaved into the JSON and fail to parse for a reason invisible from
/// either end. The daemon does not fetch `/json` today; this is a trap being removed before anything
/// steps in it.
///
/// WLED also accepts a POST to `/json` as an alias for `/json/state`, and the WLED phone app uses it.
static esp_err_t h_json_all(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method == HTTP_POST || req->method == HTTP_PUT) return h_json_state(req);
    if (req->method != HTTP_GET) return send_405(req);

    char buf[ORBIT_HTTP_BUF];
    sb_t sb;
    sb_init(&sb, buf, sizeof(buf));
    sb_str(&sb, "{\"state\":");
    build_state(&sb);
    sb_str(&sb, ",\"info\":");
    build_info(&sb, req);
    sb_str(&sb, ",\"effects\":");
    build_effects(&sb);
    sb_str(&sb, ",\"palettes\":");
    build_palettes(&sb);
    sb_ch(&sb, '}');
    return send_sb(req, &sb);
}

static esp_err_t h_api_status(httpd_req_t *req)
{
    if (req->method == HTTP_OPTIONS) return send_preflight(req);
    if (req->method != HTTP_GET) return send_405(req);

    char buf[ORBIT_HTTP_BUF];
    sb_t sb;
    sb_init(&sb, buf, sizeof(buf));
    build_status(&sb, req);
    return send_sb(req, &sb);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// /win — the legacy query endpoint
//
// Reached through the 404 handler because `daemon/src/integration/light.rs` sends `/win&FX=5` rather
// than `/win?FX=5`. With no '?', http_parser puts the whole target in the PATH field, no registered
// handler can match it, and the raw URI arrives here intact — exactly as api.h's `onNotFound` did.
//
// This is not a quirk worth working around at the daemon end: light.rs chose /win for a measured
// reason ("it answers in milliseconds on this device while the JSON endpoints stall"), and the `&`
// form is what WLED itself documents.
// ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Find `KEY=` in `uri` and read the integer after it.
///
/// The key must follow a separator, so `FX=` does not also match a hypothetical `SFX=`. Both '&' and
/// '?' count as separators, which is what makes the two spellings of the URL behave identically.
static bool win_param(const char *uri, const char *key, long *out)
{
    const size_t klen = strlen(key);
    for (const char *p = uri; *p != '\0'; p++) {
        if (*p != '&' && *p != '?') continue;
        if (strncmp(p + 1, key, klen) != 0) continue;
        if (p[1 + klen] != '=') continue;
        const char *val = p + 2 + klen;
        char *end = NULL;
        long v = strtol(val, &end, 10);
        if (end == val) return false;
        *out = v;
        return true;
    }
    return false;
}

static esp_err_t handle_win(httpd_req_t *req)
{
    state_patch_t patch;
    memset(&patch, 0, sizeof(patch));

    const char *uri = req->uri;
    long v;

    if (win_param(uri, "FX", &v)) { patch.set_fx  = true; patch.fx  = clamp_u8(v); }
    if (win_param(uri, "FP", &v)) { patch.set_pal = true; patch.pal = clamp_u8(v); }
    if (win_param(uri, "SX", &v)) { patch.set_sx  = true; patch.sx  = clamp_u8(v); }
    if (win_param(uri, "IX", &v)) { patch.set_ix  = true; patch.ix  = clamp_u8(v); }
    // No `bri_implies_on` here — see the comment on that field. `/win` has `T=` for power.
    if (win_param(uri, "A",  &v)) { patch.set_bri = true; patch.bri = clamp_u8(v); }
    if (win_param(uri, "T",  &v)) {
        patch.set_on = true;
        if (v == 2) patch.toggle_on = true; else patch.on = (v != 0);
    }
    if (win_param(uri, "LO", &v)) {
        patch.set_lor = true;
        patch.lor = (uint8_t)(v < 0 ? 0 : (v > 2 ? 2 : v));
    }

    // R/G/B are independent, so a request naming only one keeps the other two. Read before the
    // modify so the callback stays a pure field copy; the cost is that a concurrent colour write
    // between these two steps would be lost, which no client does and which api.h had no answer for
    // either.
    long r, g, b;
    const bool have_r = win_param(uri, "R", &r);
    const bool have_g = win_param(uri, "G", &g);
    const bool have_b = win_param(uri, "B", &b);
    if (have_r || have_g || have_b) {
        const orbit_node_state_t cur = orbit_state_get();
        patch.set_col = true;
        patch.col.r = have_r ? clamp_u8(r) : cur.col.r;
        patch.col.g = have_g ? clamp_u8(g) : cur.col.g;
        patch.col.b = have_b ? clamp_u8(b) : cur.col.b;
    }

    orbit_state_modify(apply_patch, &patch);

    // WLED answers /win with a small XML document. Kept minimal and kept XML: the daemon only checks
    // the status code, but anything else in the world that speaks /win expects to parse the reply,
    // and a few dozen bytes is the entire reason light.rs prefers this endpoint.
    const orbit_node_state_t st = orbit_state_get();
    char xml[192];
    sb_t sb;
    sb_init(&sb, xml, sizeof(xml));
    sb_str(&sb, "<?xml version=\"1.0\" ?><vs><ac>");
    sb_u32(&sb, st.on ? st.bri : 0);
    sb_str(&sb, "</ac><cl>");
    sb_u32(&sb, st.col.r);
    sb_str(&sb, "</cl><cl>");
    sb_u32(&sb, st.col.g);
    sb_str(&sb, "</cl><cl>");
    sb_u32(&sb, st.col.b);
    sb_str(&sb, "</cl><fx>");
    sb_u32(&sb, st.fx);
    sb_str(&sb, "</fx><sx>");
    sb_u32(&sb, st.sx);
    sb_str(&sb, "</sx><ix>");
    sb_u32(&sb, st.ix);
    sb_str(&sb, "</ix><fp>");
    sb_u32(&sb, st.pal);
    sb_str(&sb, "</fp></vs>");

    httpd_resp_set_type(req, "text/xml");
    set_common_headers(req);
    return httpd_resp_send(req, sb.buf, (ssize_t)sb.len);
}

/// api.h's `onNotFound`, and for the same three jobs: /win, the CORS preflight for anything not
/// registered, and an honest 404.
///
/// Returning ESP_OK keeps the socket open, which is what a 200 or a 404 both want. The one route that
/// must not be a plain 404 is /api/mic — see the note at the top of the file.
static esp_err_t h_not_found(httpd_req_t *req, httpd_err_code_t err)
{
    (void)err;

    if (strncmp(req->uri, "/win", 4) == 0 &&
        (req->uri[4] == '\0' || req->uri[4] == '&' || req->uri[4] == '?')) {
        return handle_win(req);
    }

    if (req->method == HTTP_OPTIONS) return send_preflight(req);

    if (strncmp(req->uri, "/api/mic", 8) == 0) {
        return send_json_literal(
            req, "503 Service Unavailable",
            "{\"ok\":false,\"error\":\"this build has no microphone: audio was dropped from the "
            "ESP-IDF port and voice is halted\"}");
    }

    httpd_resp_set_status(req, "404 Not Found");
    httpd_resp_set_type(req, "text/plain");
    set_common_headers(req);
    return httpd_resp_send(req, "not found", HTTPD_RESP_USE_STRLEN);
}

// ──────────────────────────────────────────────────────────────────────────────────────────────────
// Lifecycle
// ──────────────────────────────────────────────────────────────────────────────────────────────────

static const httpd_uri_t ORBIT_ROUTES[] = {
    { .uri = "/",           .method = HTTP_GET, .handler = h_root,       .user_ctx = NULL },
    { .uri = "/json/state", .method = HTTP_ANY, .handler = h_json_state, .user_ctx = NULL },
    { .uri = "/json/info",  .method = HTTP_ANY, .handler = h_json_info,  .user_ctx = NULL },
    { .uri = "/json/eff",   .method = HTTP_ANY, .handler = h_json_eff,   .user_ctx = NULL },
    { .uri = "/json/pal",   .method = HTTP_ANY, .handler = h_json_pal,   .user_ctx = NULL },
    { .uri = "/json",       .method = HTTP_ANY, .handler = h_json_all,   .user_ctx = NULL },
    { .uri = "/api/status", .method = HTTP_ANY, .handler = h_api_status, .user_ctx = NULL },
};
#define ORBIT_ROUTE_COUNT (sizeof(ORBIT_ROUTES) / sizeof(ORBIT_ROUTES[0]))

esp_err_t orbit_http_start(void)
{
    if (s_server != NULL) return ESP_OK;

    httpd_config_t cfg = HTTPD_DEFAULT_CONFIG();
    cfg.server_port = 80;
    cfg.max_open_sockets = ORBIT_HTTP_MAX_SOCKETS;
    cfg.max_uri_handlers = ORBIT_ROUTE_COUNT + 1;   // +1 so adding one route needs no second edit
    cfg.stack_size = 8192;                          // see the heap accounting at the top
    cfg.lru_purge_enable = true;                    // a wedged client must not lock everyone else out
    // `/json` builds four documents into one buffer and `/json/eff` walks 103 names; neither is slow,
    // but the default 5 s recv timeout is about a client that has stopped talking mid-request, and 5 s
    // of a single-tasked server held by one silent socket is a long outage for everyone else.
    cfg.recv_wait_timeout = 3;
    cfg.send_wait_timeout = 3;

    esp_err_t err = httpd_start(&s_server, &cfg);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "httpd_start failed: %s (free heap %lu)", esp_err_to_name(err),
                 (unsigned long)esp_get_free_heap_size());
        s_server = NULL;
        return err;
    }

    for (size_t i = 0; i < ORBIT_ROUTE_COUNT; i++) {
        err = httpd_register_uri_handler(s_server, &ORBIT_ROUTES[i]);
        if (err != ESP_OK) {
            // A half-registered server would answer some routes and 404 the rest, which is the most
            // confusing possible outcome — the daemon would report the strip as present and broken.
            ESP_LOGE(TAG, "could not register %s: %s", ORBIT_ROUTES[i].uri, esp_err_to_name(err));
            httpd_stop(s_server);
            s_server = NULL;
            return err;
        }
    }

    err = httpd_register_err_handler(s_server, HTTPD_404_NOT_FOUND, h_not_found);
    if (err != ESP_OK) {
        // /win lives in here, and light.rs's effect path is the only caller of it. Losing it silently
        // would make `orbitctl light effect <name>` fail with a 404 nobody could explain.
        ESP_LOGE(TAG, "could not register the 404 handler: %s", esp_err_to_name(err));
        httpd_stop(s_server);
        s_server = NULL;
        return err;
    }

    ESP_LOGI(TAG, "listening on :80 (%u routes, free heap %lu)", (unsigned)ORBIT_ROUTE_COUNT,
             (unsigned long)esp_get_free_heap_size());
    return ESP_OK;
}

void orbit_http_stop(void)
{
    if (s_server == NULL) return;
    httpd_stop(s_server);
    s_server = NULL;
    ESP_LOGI(TAG, "stopped (free heap %lu)", (unsigned long)esp_get_free_heap_size());
}
