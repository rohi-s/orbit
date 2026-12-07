#!/usr/bin/env python3
"""Evaluate a candidate ASR model on Orbit's Hinglish command set — backlog #69.

The question this answers is *not* WER. It is: **does the anchor matcher in `intent.rs` accept what
this model writes?** A model that mis-transcribes and still lands the right intent at a high score is
worth more here than an accurate one whose output the matcher refuses, because the matcher's verdict
is the whole difference between a ~0.4 s anchor hit and a ~2.2 s trip through Qwen.

That is why every transcript is piped through `orbitctl match`, which is a dry run: it prints the
intent it *would* fire and never touches a relay. Nothing here plays audio and nothing here sends a
`VoiceCommand`.

Subcommands
    corpus          synthesise the test corpus with Piper, plus the real mic samples
    whisper DIR     one faster-whisper / CTranslate2 model over the corpus
    vosk            the current English+Hindi Vosk pair, via orbit-stream.py's own protocol
    table FILE...   render the result files as one markdown table

**One model per process, by design.** The machine has 15 GB and a wake-word trainer already holds
~3 GB, so loading two recognisers at once is how you kill the user's editor. Each `whisper` run loads
one model, reports its own peak RSS from `ru_maxrss`, and exits — the release is the process exit,
which is the only release that is actually reliable.
"""

import argparse
import json
import os
import re
import resource
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REFS = os.path.expanduser("~/orbit-references")
HI_VOICE = f"{REFS}/piper/hi_IN-rohan-medium.onnx"
EN_VOICE = f"{REFS}/piper/en_GB-alba-medium.onnx"
MIC = f"{REFS}/mic-samples"

# Written in Devanagari *with the English loanwords also in Devanagari*, because that is how Hinglish
# is actually spoken and it is the only way a Hindi TTS voice will pronounce it right — "light" typed
# in Latin would come out of an Indic voice as spelled-out letters or not at all.
CORPUS = [
    # id,   text,                                   voice, gloss,                          expected
    ("h01", "लाइट ऑन कर दो", "hi", "light on kar do", "relay.main.on"),
    ("h02", "मेन लाइट बंद कर दो", "hi", "main light band kar do", "relay.main.off"),
    ("h03", "क्या लाइट्स ऑन है", "hi", "kya lights on hai", "query.light"),
    ("h04", "फोन की बैटरी कितने परसेंट है", "hi", "phone ki battery kitne percent hai", "query.battery"),
    ("h05", "पंखा तेज़ करो", "hi", "pankha tez karo", "fan speed up"),
    ("h06", "फैन की स्पीड तीन कर दो", "hi", "fan ki speed teen kar do", "fan.speed(3)"),
    ("h07", "पंखा बंद कर दो", "hi", "pankha band kar do", "fan.speed(0)"),
    ("h08", "नाइट लैंप ऑन कर दो", "hi", "night lamp on kar do", "relay.night.on"),
    ("h09", "नाइट लाइट ऑफ कर दो", "hi", "night light off kar do", "relay.night.off"),
    ("h10", "म्यूजिक पॉज़ कर दो", "hi", "music pause kar do", "media.pause"),
    ("h11", "अगला गाना बजाओ", "hi", "agla gaana bajao", "media.next"),
    ("h12", "स्ट्रिप को नीला कर दो", "hi", "strip ko neela kar do", "lights.colour(blue)"),
    ("h13", "लैपटॉप लॉक कर दो", "hi", "laptop lock kar do", "lock"),
    ("h14", "मूवी मोड लगा दो", "hi", "movie mode laga do", "profile(movie)"),
    ("h15", "टाइम क्या हुआ है", "hi", "time kya hua hai", "query.time"),
    ("h16", "पंखा कितने पर चल रहा है", "hi", "pankha kitne par chal raha hai", "query.fan"),
    # English controls. Not a nice-to-have: English working today is the constraint on every change
    # here, so a candidate that improves Hinglish and breaks these is rejected on the spot.
    ("e01", "turn on the main light", "en", "(English control)", "relay.main.on"),
    ("e02", "turn off the main light", "en", "(English control)", "relay.main.off"),
    ("e03", "what is the battery at", "en", "(English control)", "query.battery"),
    ("e04", "set the fan speed to three", "en", "(English control)", "fan.speed(3)"),
]

# The only non-synthetic audio in the set: the user's own voice through the actual ESP microphone.
# Reference text unknown, so they are scored on whether the matcher still lands the same intent, not
# against a transcript.
REAL = [("r01", "room-a-raw.wav"), ("r02", "room-b-raw.wav"), ("r03", "room-c-raw.wav")]

BIAS_PROMPT = os.environ.get(
    "ORBIT_BIAS_PROMPT",
    "Orbit smart home commands: turn on the main light, turn off the night light, "
    "set the fan speed to three, what is the battery, lock the screen, movie mode.",
)


def corpus_dir(base):
    return os.path.join(base, "wav")


def build_corpus(base):
    """Render every sentence to 16 kHz mono s16le — the exact format the daemon captures."""
    out = corpus_dir(base)
    os.makedirs(out, exist_ok=True)
    manifest = []
    for cid, text, voice, gloss, expect in CORPUS:
        wav = os.path.join(out, f"{cid}.wav")
        if not os.path.exists(wav):
            raw = os.path.join(out, f"{cid}.raw.wav")
            model = HI_VOICE if voice == "hi" else EN_VOICE
            subprocess.run(["piper", "-m", model, "-f", raw],
                           input=text.encode(), check=True, capture_output=True)
            # Piper's Indic voices are 22.05 kHz; the pipeline is 16 k mono s16le and a resample
            # mismatch is a silent accuracy loss, not an error.
            subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", raw,
                            "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le", wav], check=True)
            os.remove(raw)
        manifest.append({"id": cid, "wav": wav, "said": text, "gloss": gloss,
                         "expect": expect, "voice": voice, "real": False})
    for cid, name in REAL:
        src = os.path.join(MIC, name)
        if not os.path.exists(src):
            continue
        manifest.append({"id": cid, "wav": src, "said": "(unknown — real recording)",
                         "gloss": f"real mic capture {name}", "expect": "(unknown)",
                         "voice": "real", "real": True})
    path = os.path.join(base, "manifest.json")
    with open(path, "w") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=1)
    print(f"corpus: {len(manifest)} utterances -> {out}")
    return manifest


def load_manifest(base):
    with open(os.path.join(base, "manifest.json")) as f:
        return json.load(f)


# `orbitctl match` prints a bare `(67%)` for most intents but `(100%, number 3)` when the intent
# carries a slot, so the percentage is not always the last thing in the bracket. Getting this wrong
# silently scored every fan-speed and colour command as a refusal.
MATCH_RE = re.compile(r"would run:\s*(\S+)\s*\((\d+)%([^)]*)\)")


def match(text):
    """Ask the real matcher what it would do. Dry run — `match` never sends a command."""
    if not text.strip():
        return {"intent": None, "score": 0}
    p = subprocess.run(["orbitctl", "match", text], capture_output=True, text=True)
    m = MATCH_RE.search(p.stdout)
    if m:
        return {"intent": m.group(1), "score": int(m.group(2)),
                "slot": m.group(3).strip(" ,") or None}
    return {"intent": None, "score": 0, "raw": p.stdout.strip()[:120]}


def peak_rss_mb():
    return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0


def run_whisper(base, model_dir, label, language, out_path):
    from faster_whisper import WhisperModel

    manifest = load_manifest(base)
    t0 = time.time()
    model = WhisperModel(model_dir, device="cpu", compute_type="int8")
    load_ms = int((time.time() - t0) * 1000)
    rss_after_load = peak_rss_mb()

    rows = []
    for item in manifest:
        t = time.time()
        segs, info = model.transcribe(
            item["wav"], language=language, beam_size=5,
            initial_prompt=BIAS_PROMPT, vad_filter=True,
        )
        text = " ".join(s.text.strip() for s in segs).strip()
        ms = int((time.time() - t) * 1000)
        rows.append({**{k: item[k] for k in ("id", "said", "gloss", "expect", "real")},
                     "text": text, "ms": ms, "match": match(text)})
        print(f"  {item['id']:>4} {ms:>5} ms  {text[:70]!r}", flush=True)

    res = {"engine": "faster-whisper", "label": label, "model_dir": model_dir,
           "language": language, "load_ms": load_ms,
           "rss_after_load_mb": round(rss_after_load, 1),
           "peak_rss_mb": round(peak_rss_mb(), 1), "rows": rows}
    with open(out_path, "w") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
    lat = sorted(r["ms"] for r in rows)
    print(f"{label}: load {load_ms} ms, median {lat[len(lat)//2]} ms, "
          f"max {lat[-1]} ms, peak RSS {res['peak_rss_mb']} MB -> {out_path}")


def run_vosk(base, out_path):
    """The current pair, driven through orbit-stream.py's own length-prefixed protocol.

    Fed in 4000-byte chunks — the same shape the daemon sends — so the measured latency is the one
    that matters for a streaming decoder: the cost of the *final* result once the audio has stopped,
    not the cost of decoding the whole clip.
    """
    manifest = load_manifest(base)
    env = dict(os.environ)
    proc = subprocess.Popen([sys.executable, os.path.join(HERE, "orbit-stream.py")],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env)
    hello = json.loads(proc.stdout.readline())
    if not hello.get("ok"):
        print("vosk sidecar failed:", hello)
        return
    print("vosk ready:", hello.get("models"), f"{hello.get('load_ms')} ms load")

    rows = []
    for item in manifest:
        with open(item["wav"], "rb") as f:
            pcm = f.read()
        pcm = pcm[44:] if pcm[:4] == b"RIFF" else pcm
        t = time.time()
        for i in range(0, len(pcm), 4000):
            chunk = pcm[i:i + 4000]
            proc.stdin.write(struct.pack(">I", len(chunk)) + chunk)
        proc.stdin.write(struct.pack(">I", 0))
        proc.stdin.flush()
        finals = {}
        while len(finals) < len(hello["langs"]):
            line = json.loads(proc.stdout.readline())
            if "final" in line:
                finals[line["lang"]] = line
        stream_ms = int((time.time() - t) * 1000)
        per = {}
        for lang, fin in finals.items():
            per[lang] = {"text": fin["final"], "final_ms": fin["ms"],
                         "match": match(fin["final"])}
        # The daemon picks whichever transcript the matcher scores highest — reproduce that here.
        best = max(per.items(), key=lambda kv: kv[1]["match"]["score"])
        rows.append({**{k: item[k] for k in ("id", "said", "gloss", "expect", "real")},
                     "per_lang": per, "chosen_lang": best[0], "text": best[1]["text"],
                     "match": best[1]["match"], "ms": stream_ms})
        print(f"  {item['id']:>4} {stream_ms:>5} ms  [{best[0]}] {best[1]['text'][:60]!r} "
              f"-> {best[1]['match']['intent']} {best[1]['match']['score']}%", flush=True)

    proc.stdin.close()
    proc.wait(timeout=20)
    res = {"engine": "vosk-pair", "label": "Vosk en+hi (current)",
           "models": hello.get("models"), "load_ms": hello.get("load_ms"), "rows": rows}
    with open(out_path, "w") as f:
        json.dump(res, f, ensure_ascii=False, indent=1)
    print(f"vosk -> {out_path}")


def table(paths):
    results = []
    for p in paths:
        with open(p) as f:
            results.append(json.load(f))
    ids = [r["id"] for r in results[0]["rows"]]
    for res in results:
        rows = {r["id"]: r for r in res["rows"]}
        hit = sum(1 for i in ids if rows[i]["expect"] != "(unknown)"
                  and rows[i]["match"]["intent"] and rows[i]["match"]["score"] >= 67)
        print(f"\n### {res['label']}  (accepted at >=60%: {hit})")
        print("| id | expected | transcript | intent | score | ms |")
        print("|---|---|---|---|---|---|")
        for i in ids:
            r = rows[i]
            print(f"| {i} | {r['expect']} | {r['text'] or '(empty)'} | "
                  f"{r['match']['intent'] or '—'} | {r['match']['score']}% | {r['ms']} |")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["corpus", "whisper", "vosk", "table", "rematch"])
    ap.add_argument("args", nargs="*")
    ap.add_argument("--base", default=os.path.expanduser("~/orbit-references/hindi-eval"))
    ap.add_argument("--label", default=None)
    ap.add_argument("--language", default="en")
    ap.add_argument("--out", default=None)
    a = ap.parse_args()

    os.makedirs(a.base, exist_ok=True)
    if a.cmd == "corpus":
        build_corpus(a.base)
    elif a.cmd == "whisper":
        d = a.args[0]
        label = a.label or os.path.basename(d.rstrip("/"))
        out = a.out or os.path.join(a.base, f"res-{label}.json")
        run_whisper(a.base, d, label, a.language, out)
    elif a.cmd == "vosk":
        run_vosk(a.base, a.out or os.path.join(a.base, "res-vosk.json"))
    elif a.cmd == "rematch":
        # Re-score stored transcripts without reloading a model. The matcher is cheap and the
        # recognisers are not, so a fix to the scoring must never mean re-running the ASR.
        for path in a.args:
            with open(path) as f:
                res = json.load(f)
            for r in res["rows"]:
                r["match"] = match(r["text"])
                for lang, per in r.get("per_lang", {}).items():
                    per["match"] = match(per["text"])
                if "per_lang" in r:
                    best = max(r["per_lang"].items(), key=lambda kv: kv[1]["match"]["score"])
                    r["chosen_lang"], r["text"] = best[0], best[1]["text"]
                    r["match"] = best[1]["match"]
            with open(path, "w") as f:
                json.dump(res, f, ensure_ascii=False, indent=1)
            print("rematched", path)
    elif a.cmd == "table":
        table(a.args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
