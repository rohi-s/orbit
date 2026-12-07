# The desk companion

**Asked for 2026-09-23**, and the ask was a correction rather than a feature request:

> the current ai on the server? it responds slow, it doesnt talk to me, but only answers back after
> delay of the comand sit did, it doesnt feel like a buddy … i dont want another command centre, i
> alsready have vc 02, i want actualy ai companion

So the target is not a bigger intent table. It is something that answers, talks back, and feels
present.

---

## Why it feels slow, measured rather than guessed

From `orbit-wake`'s own event log on the hub, and it is worth being precise because **none of the
delay is the AI**:

| stage | cost | what it is |
|---|---|---|
| `MIN_UTTER` | **2.2 s** | the recorder refuses to stop before this, however short the command |
| `SILENCE_END` | **1.2 s** | then it waits for this much quiet |
| `MAX_UTTER` | **8.0 s** | several real commands hit the full ceiling |
| Whisper `small` | **1.85 s** | steady, and the only part that is actually thinking |
| laptop speaker poll | **up to 1 s** | `orbit-speaker.py` polls `/recent` once a second |

A one-second command therefore costs **~5.7 s at best**. The log has several at `secs: 8.0` — about
**11 s** — and those are the user repeating themselves because nothing had happened yet, which the
recorder then dutifully recorded.

Two more, from the same source:

* **13 spoken phrases against 31 intent patterns.** Eighteen commands reply with silence *by design*.
* The wake indication dips the strip to 35% brightness for 180 ms. On an already-lit strip that is
  genuinely easy to miss. "Subtle" was asked for and delivered; it was the wrong call.

**Silence after a wake word is what makes a person repeat themselves**, which is what produces the
8-second case. Fixing the feel fixes the latency twice over.

---

## What already exists and was never joined up

* **`qwen2.5-3b-instruct-q4_k_m.gguf`**, in `~/orbit-references/models/` on the laptop.
* A **three-tier responder** documented in `STATUS.md` — phrase grammar (~50 ms), anchor matcher,
  then the 3B for novel sentences, *"reached only when the cheaper tiers decline"*. Measured at
  **1.78 s** for "any idea what song this is" and **3.96 s** for "do you happen to know how much
  charge my phone has left", on the laptop's **15 W i5-8350U**.
* The hub is the better machine for it: **i5-8500T, 6 cores, 5 GB free** — a 35 W desktop part. The
  published numbers are therefore an upper bound here, not a target.

The tiering is the right design. It was built for the laptop, halted on 2026-08-31, and the hub's
always-listening path was written later without it.

---

## The shape: answer at the speed the question deserves

A companion is not one latency. It is five, and the trick is that the *first* one is instant.

| tier | budget | what it covers | how |
|---|---|---|---|
| 0 — presence | **<100 ms** | "I heard you" | LED flash + a short sound, fired on the wake word, before anything is transcribed |
| 1 — facts | **<300 ms** | time, date, are the lights on, what is playing, phone battery | answered from state already held; no model, no network |
| 2 — the room | **<1 s** | the existing 31 intents | today's regex tier, unchanged |
| 3 — the world | **1–3 s** | weather, sunset, anything needing an API | HTTP, with a spoken filler first |
| 4 — conversation | **2–4 s** | everything else | the 3B, with a spoken filler first |

**Tier 0 is the whole trick.** It converts "five seconds of silence" into "it heard me instantly and
then answered", and it costs nothing. Tiers 3 and 4 are allowed to be slow *provided they say
something first* — a person will wait through "let me think" and will not wait through nothing.

---

## Phases

### Phase 1 — make it feel present (no new hardware, nothing to buy)

1. **Instant acknowledgement.** Bright, distinct LED flash plus a short spoken token the moment the
   wake word fires.
2. **Cut the dead time.** `MIN_UTTER` 2.2 → ~0.6 s and `SILENCE_END` 1.2 → ~0.6 s. The 2.2 s floor
   was set when the noise floor was 336 under the old `afftdn` chain; that chain is gone and the
   floor is now 150–200 against `SPEECH_RMS` 260, so the reason for it no longer exists.
3. **Always answer.** A spoken reply for every intent, including "I didn't catch that" — the silence
   is what causes the repeat that causes the 8-second recording.
4. **Push, don't poll.** The laptop's 1 s poll becomes a push, or drops to ~250 ms.

Expected: **~2 s end to end, with acknowledgement inside 100 ms**, against 5.7–11 s now.

### Phase 2 — a mouth — **done 2026-09-23**

`piper` as a *subprocess* costs ~5 s per invocation because it reloads its ONNX model every time,
which is why the 13 phrases were pre-rendered to disk — a closed phrase list is a command
acknowledger, not a voice.

Loaded as a **library in `orbit-speaker.py`** the model is paid for once, at startup:

| | before | after |
|---|---|---|
| model load | 5 s, **per phrase** | 4.16 s, **once** |
| `"Yeah?"` (0.56 s of audio) | ~5 s | **0.86 s** end to end |
| a full sentence | ~5 s | **436 ms to first audio** |

Synthesis runs faster than realtime (2.73 s of audio in 0.45 s), so chunks are written to `aplay` as
they arrive — speech starts at the first chunk and the pipe never underruns.

The disk cache went with it. It existed solely to dodge the 5 s reload; against 114 ms it buys
nothing and costs staleness, since changing the voice would leave the old one saying the common
phrases in a different accent.

`GET /say?text=…` was added to the hub at the same time. It was the test hook, and it is the seam
every later tier needs: a weather answer, an LLM reply and a timer going off are all "something
happened, say this", and none of them should have to know which machine owns the speaker.

### Phase 3 — the brain — **done 2026-09-23**

Move the 3B to the hub, keep it resident (`mlock`, as the laptop's sidecar did — paging it back from
an HDD would be ruinous), and wire it as tier 4 behind the cheap tiers. **Measure on the 8500T before
promising anything**; the 1.78–3.96 s figures are from a different, slower CPU.

### Phase 4 — a face

The 0.96" OLED, on the C3 that already drives the strip. **This is the risky one and it is last for
that reason.** The C3 has **29 KB of flash free** (1,281,728 of 1,310,720), an SSD1306 driver is
typically 15–30 KB plus a framebuffer, OTA to that image already fails unpredictably, and the board
browns out under load at −80 dBm while driving 99 LEDs. It needs a partition change, which cannot go
over the air, so it needs a USB session with the board in hand.

---

## The decision that is not mine

Conversation can be local or cloud, and the honest trade is:

* **Local 3B on the hub** — nothing leaves the house, ~2–4 s per reply, and weather still needs the
  internet regardless.
* **A cloud API** — sub-second first token and far better answers, at the cost of sending the room's
  speech to somebody else. This is what the ESP32 "pocket AI" devices do, and it is precisely what
  the hub was built to avoid.

Starting local, because that is the standing decision. Revisit if 2–4 s proves to be the thing that
stops it feeling like a companion.

---

## What changed after the first day of using it

Every item here came from the thing being used rather than from the plan, which is the point of
shipping it early.

### The filler was the loudest thing about it

*"it says 'let me think' again and again … for almost every query of mine."* It was spoken before
every model answer, unconditionally. With sentence streaming the first sentence usually lands in
1.6-2.4 s and the wake acknowledgement has **already** said "I heard you" — so a stock phrase in
between is noise that makes the wait feel longer, not shorter.

Now a timer fires it only if nothing has arrived by **1.9 s**, and the first sentence cancels it. In
normal use it never speaks at all.

### The brain was starving the ear

Transcription is a steady 1.85 s, except it wasn't: the log had **6.42 s and 18.65 s**. `llama-server`
had all six cores, so Whisper got what was left. At 18 s the capture had already hit its 8 s ceiling
and Whisper returned `"Don't forget to like, comment, subscribe and share!"` — its signature
hallucination when starved and handed noise.

`--threads 4`. Two cores kept for the ear. The brain lost a little speed and stopped eating the thing
that feeds it.

### A dead light switch was adding six seconds to every sentence

The model is given the room's state as context, which reads the ESP. The ESP hangs often enough to
have its own GOTCHAS entry, and with a 6 s timeout **every conversational reply gained six seconds** —
measured 7.4-11.8 s against 1.4-2.7 s with a live node.

Cached for 5 s, timeout cut to 1.5 s, and failures cached too so a dead node is asked once every few
seconds rather than once per sentence. A companion must not get slower because a light switch is
sulking.

### Facts given, not fetched

Tool calling is the usual answer to "make it smarter" and it is the wrong shape at 8.6 tokens/s: the
model would generate a call, wait, then generate a reply — two generations, roughly five seconds, to
answer something the regex tiers answer in three milliseconds.

Instead the clock, the room and any cached weather go into the system prompt. A few dozen prompt
tokens at 63 t/s, and it means *any* phrasing gets a correct answer rather than only the wordings the
regexes recognise:

```
is it warm out?        +2.7s  Yes, it's warm, 26 degrees with mostly clear skies.
what's today again?    +1.4s  Today is Thursday, 24th September.
should I open a window? +1.8s Yes, it's warm and you might need some fresh air.
```

None of those match any pattern. All three were "I'm not sure what you mean" the day before.

### The first sentence is the latency

Asked for "two or three sentences", the model opens with a 25-word sentence and the first audio lands
at **4.9 s**. Asked for a *short* first sentence and then the detail, the same answer starts speaking
at **1.6-2.4 s** and still runs to two or three sentences. With streaming TTS the length of sentence
one is the perceived latency of the whole reply — a prompt-level fix worth more than any model swap.

### Things it now understands that it did not

* **Dismissal** — "bye", "thanks", "you may go", "that's all" stand it down instantly, close the
  follow-up window and clear the conversation. Silence closes the window too, but saying you are
  done should not take seven seconds to be believed.
* **Off has more words than "off"** — "stop the fan", "kill the night light", "shut the light".
* **"goodnight" no longer darkens the room.** It mapped to all-three-relays-off: one short word that
  Whisper produces readily from noise, wired to the most destructive action available and undoable
  only by turning three things back on. It needs "goodnight orbit" or "turn everything off" now.
* **A varied acknowledgement** — "Yes?", "Hanji?", "Hey?", "Yeah?", "Haan?" — because the same
  syllable several times an hour stops sounding like a person. "Mm?" is excluded: piper's phonemiser
  spells it out as "em em".

### The method that was actually wrong

Three separate edits to `wake.py` used index-based region replacement and silently swallowed a
function: `blink()` once and `decide()` twice. **All three shipped**, and each broke the room in a way
only speaking into the microphone would reveal.

Two things fixed that, and neither is "be more careful":

* **`check_names.py`** — parses the file and fails if it calls a name it never defines. It found the
  missing `decide` immediately, and runs before every deploy.
* **`test_decide.py`** — 24 checks over the whole tier decision, runnable without a microphone. It
  caught "are the lights on" *switching the light on* before that reached the user.

### Speculative decoding: measured, and not adopted

The obvious next speed lever, and it does nothing here. `llama.cpp` supports it (`-md`), a 0.5B
drafter from the same family was fetched so the tokenizer matches, and both configurations were
benchmarked back to back on the same three prompts:

| | replies |
|---|---|
| plain | 1.8 s / 1.5 s / 1.7 s |
| `-md` 0.5B, `--spec-draft-n-max 8` | 1.9 s / 1.9 s / 1.8 s |

No gain, marginally worse. Two reasons it was never going to pay on this box: on CPU the drafter
competes for the **same four threads** as the model verifying it, and replies of 11-15 tokens are far
too short to amortise the speculation overhead. It earns its keep on a GPU, where the draft runs in
parallel and generations are long.

The 491 MB drafter is kept — it would be worth retrying if replies ever get much longer, or if the
hub ever gets a GPU. Recorded here so nobody spends the afternoon again.

### And why the model was *not* upgraded

Qwen3-4B fits the RAM budget and is a better model. It is also roughly 30% slower at this
quantisation, and **speed has been the whole complaint** — "it responds slow", "it doesn't feel like
a buddy". Trading 2 s replies for 3 s ones to gain a little polish is the wrong direction while
latency is what the user notices.

The order that actually paid, largest first, and none of it was the model:

1. the first sentence short — **4.9 s → 1.6-2.4 s** to first audio
2. not blocking on a dead ESP — **7.4-11.8 s → 1.4-2.7 s**
3. leaving the ear two cores — transcription **18.6 s → 1.85 s** in the bad case
4. dropping the unconditional filler — one fewer spoken phrase per query
