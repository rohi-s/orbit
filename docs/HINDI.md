# Hindi speech in Orbit — what is possible, measured

Investigation of 2026-08-31, answering *"can you investigate if there is anything possible with hindi
speech? input or output or both?"*

**Short answer.** Both directions are possible, and the output side is nearly free. The input side has a
better answer than expected: **Vosk's small Hindi model is both faster and more accurate on Hinglish than
anything Whisper does**, and Qwen2.5-3B — already resident — understands Devanagari well. The one thing
that must happen first is not a feature: **speaking Hinglish at the pipeline as it stands today fires the
wrong mains relay**, and that is measured, not theoretical.

---

## 0. How this was measured, and what that does not cover

Everything below was measured on this i5-8350U. No audio was played — the user is in an office, speech
output is disabled in `~/.config/orbit/speak.json` and the wake microphone is muted. Neither was touched.

**Test audio is synthesised, not spoken.** 20 utterances (18 Hindi/Hinglish, 2 English controls) were
rendered with Piper's `hi_IN-rohan-medium` voice to 16 kHz mono s16 — the exact format
`write_wav_16k_mono` produces — and fed to each recogniser. This is the same compromise `intent.rs`
already documents for English, where three of its four worked examples are mis-transcriptions of
espeak-ng output. The sentences and their expected intents are listed in §7 below.

That matters for reading the numbers:

* **Relative comparisons between recognisers are trustworthy** — every model saw identical audio.
* **Absolute accuracy is optimistic for Vosk and pessimistic for Whisper.** TTS speech is clean,
  studio-paced and free of room noise, which flatters a small acoustic model. Whisper's weakness here is
  mostly *not* acoustic (see §2) so it would not recover much on real speech.
* **Nothing about the user's own voice, accent or microphone is measured.** The INMP441 delivers speech at
  1.7% of full scale (already in `BACKLOG.md`), and that will dominate real accuracy.

**Untested and flagged as such throughout:** anything needing the user to speak, and the wake word (§6),
whose model was still training when this was written.

**Downloaded** (~180 MB total): `vosk-model-small-hi-0.22`, `vosk-model-small-en-in-0.4`,
`hi_IN-rohan-medium`, `hi_IN-priyamvada-medium`. `faster-whisper` `base`/`small`/`medium` multilingual
were already in `~/.cache/huggingface` — nothing needed fetching for the Whisper measurements.

---

## 1. The hazard: Hinglish today does not fail, it misfires

This is the finding that should be acted on regardless of whether Hindi is ever supported.

`orbit-transcribe.py` calls Whisper with `language="en"` and conditions it on `BIAS_PROMPT`, a list of
the twenty canonical command phrases. Handed Hindi audio, that combination does not return nonsense that
the anchor matcher would refuse. It maps Hindi phonetics **onto exact English command phrases**, which
then score 100%.

Run through the real matcher with `orbitctl match` (the documented dry run — no relay was fired):

| said (Hinglish) | means | Whisper `base`, `language="en"`, bias | matcher verdict |
|---|---|---|---|
| पंखा बंद करो | **fan OFF** | `fan speed one. fan speed one.` | **would run `fan.speed` (100%, number 1)** |
| छत का बल्ब बंद कर दीजिए | **ceiling bulb OFF** | `turn on the light.` | **would run `relay.main.on` (67%)** |
| बड़ी लाइट बंद कर दो | **big light OFF** | `light green. light green.` | would run `lights.colour` (100%) |
| फैन तेज़ कर दो | fan **faster** | `fan speed one.` | would run `fan.speed` (100%, number 1) |
| पंखा धीमा कर दो | fan **slower** | `fan speed one.` | would run `fan.speed` (100%, number 1) |
| बत्ती बुझा दो | **light OFF** | `battery charger.` | would run `query.battery` (100%) |
| नाइट लैंप जला दो | night lamp ON | `night lamp green.` | would run `lights.colour` (100%) |

Two of these invert the user's intent on a mains relay: a request to switch the ceiling bulb **off**
switches it **on**, and a request to switch the fan **off** sets it to speed **one**. This is precisely
the failure `intent.rs` protects against for English — *"guessing the verb on a mains relay is how a
request to switch something off switches it on"* — and the protection does not apply, because the
transcript is not a fuzzy near-miss. It is a verbatim command phrase the model invented.

The refusal path cannot help. It scores *how well the transcript matches a command*, and the transcript
matches perfectly. The bad input is upstream.

**A second, separate defect in the same table.** The bias prompt on out-of-language audio triggers
Whisper repetition loops:

```
said:  यहाँ बहुत अंधेरा है, लाइट जला दो ना   ("it's very dark here, put the light on")
heard: light red. light red. light red. …  ×75      — 23,224 ms
```

23 seconds, in a pipeline whose entire design goal is to answer in under two. The same corpus produced a
19 s outlier under `language="hi"`. There is no timeout on the Whisper request that would cut this short.

### Also: a Hindi question becomes a command

`is_question()` decides interrogatives by the **first** word (plus a literal `?`). Hindi marks questions
with a clause-**final** particle:

```
$ orbitctl match "light on hai kya"     # "is the light on?"
  would run: relay.main.on  (67%)
```

The English equivalent is handled correctly (`is the light on` → the `query.*` intents only). The Hindi
word order defeats it, and the result is that asking after the state of the ceiling light switches it on
— the exact bug the `asking` branch was added to fix.

---

## 2. Input: what each recogniser actually does

### Vosk — the surprise, and the recommendation

`vosk-model-small-hi-0.22` (42 MB zipped, 79 MB on disk). Measured with the daemon's own framing —
2560-byte chunks, matching `CHUNK` in `wake.rs` — timing only the `AcceptWaveform` calls:

| model | RTF | load | mean final | Hinglish result |
|---|---|---|---|---|
| `vosk-model-small-hi-0.22` | **0.218** | 1099 ms | 42 ms | **16 of 18 near-exact** |
| `vosk-model-small-en-us-0.15` (today) | 0.222 | 756 ms | 63 ms | unusable |
| `vosk-model-small-en-in-0.4` (Indian English) | 0.165 | 1313 ms | 81 ms | poor, and worse on English |

The Hindi model is **as fast as the English one already in use** — 0.218 vs 0.222 in the same harness,
i.e. comfortably inside the "faster than realtime" property the whole streaming path exists for. (Both
measure faster than the 0.45x recorded in `orbit-stream.py`'s docstring; that figure was taken under a
different load. The like-for-like comparison is the meaningful one, and it says swapping the model costs
nothing in latency.)

Accuracy is genuinely good:

```
said:  लाइट ऑन कर दो             heard: लाइट ऑन कर दो          exact
said:  बड़ी लाइट बंद कर दो        heard: बड़ी लाइट बंद कर दो     exact
said:  पंखा बंद करो              heard: पंखा बंद करो           exact
said:  बत्ती बुझा दो              heard: बत्ती बुझा दो           exact
said:  क्या लाइट ऑन है           heard: क्या लाइट ऑन है        exact
said:  छत का बल्ब बंद कर दीजिए    heard: छत का बल्ब बंद कर दीजिए  exact
said:  लैपटॉप लॉक कर दो          heard: लैपटॉप लॉक कर दो        exact
said:  यहां बहुत अंधेरा है, लाइट जला दो ना   heard: यहां बहुत अंधेरा है लाइट जला दो ना   exact
```

Note it handles **English loanwords inside Hindi correctly** — लाइट, स्ट्रिप, लैपटॉप, मूवी, बैटरी, टाइम all
came back right. That is what makes it viable for Hinglish rather than only for formal Hindi.

**Two failures, both worth knowing:**

* **`फैन` (fan) is effectively out of vocabulary.** It came back as `शयन` ("sleep") and `स्वयं` ("self") —
  and `शयन` is semantically close enough to "bedside" that it then routed to `relay.night.on`. Meanwhile
  the native word `पंखा` (pankha) was transcribed perfectly every time. If Hindi ships, prefer `पंखा`.
* `रोक` (stop) → `रोग` (disease), one character. Harmless — the LLM recovered it.

**English through the Hindi model is unusable**, as expected: `turn on the main light` → `तुरंत ने मेन लाइन`.
There is no single model that serves both. See §4.

### Whisper — slower, worse, and unpredictable on Hindi

| config | mean/utt | verdict |
|---|---|---|
| `base`, `language="en"`, bias (**today**) | 2801 ms | dangerous, see §1; one 23 s loop |
| `base`, `language="hi"`, English bias | 1588 ms | romanised mush, hallucinates commands |
| `base`, `language="hi"`, no bias | 3215 ms | **emits Urdu script** on ~1/3; one 19 s outlier |
| `base`, auto-detect | 3504–5195 ms | see below — a regression for English too |
| `small`, `language="hi"`, no bias | 6147 ms | clean Devanagari, still worse than Vosk |
| `small`, `language="en"`, bias | 5828 ms | *translates* to commands; 4–16 s |

Three things are worth spelling out.

**`base` cannot write Devanagari reliably.** With `language="hi"` and no bias prompt it produced
Perso-Arabic (Urdu) script for a third of the corpus — `بڑی لائٹ بندھکل دو` for बड़ी लाइट बंद कर दो. Hindi and
Urdu are the same spoken language, and `base` has not got the capacity to keep the scripts apart. An
intent layer downstream would have to handle two scripts, or refuse.

**`small` is the threshold where Hindi transcription becomes clean — and it still loses to Vosk.**

| said | Vosk small hi (RTF 0.218) | Whisper `small` hi (6147 ms) |
|---|---|---|
| लाइट ऑन कर दो | लाइट ऑन कर दो *(exact)* | लाई तोन कर दो |
| पंखा बंद करो | पंखा बंद करो *(exact)* | पंका बन्द करो |
| बत्ती बुझा दो | बत्ती बुझा दो *(exact)* | बत्ती भुचादो |
| गाना रोक दो | गाना रोग दो | गाना रोभ्द |

Vosk wins on quality at roughly **1/30th** of the cost. On this corpus, on TTS audio, with the caveat in
§0 — but the margin is large and consistent, and Vosk's published WER for this model (20.9 / 24.7 on the
IITM and MUCS challenge sets) is credible independent evidence that it is not a fluke of the test audio.

**`small` with `language="en"` translates Hinglish into the command vocabulary**, which is a genuinely
interesting trick and still not worth it:

```
पंखा बंद करो            -> "turn off the fan."            correct
बड़ी लाइट बंद कर दो      -> "turn off the main light."      correct
लैपटॉप लॉक कर दो        -> "Lock the laptop."              correct
स्ट्रिप को नीला कर दो     -> "strip blue."                  correct
बत्ती बुझा दो            -> "turn on the lights."          WRONG DIRECTION
```

The existing English anchor matcher would handle most of those unchanged. But it costs 4–16 s per
utterance, and it still inverts बुझा (extinguish) into "on" — so it does not remove the §1 hazard, it
just makes it rarer and slower.

### Auto-detection: do not

Asked directly. The answer is a clear no, and it is not marginal.

`base` with `language=None` detected `hi` for only 14 of 20 clips. The rest: `ja` ×2, `ms`, `id`, `th`,
`en` — with output to match (`バッティブチャード` for बत्ती बुझा दो). Worse, **it breaks English, which works today**:

```
said:  turn on the main light
today (language="en"):  "turn on the main light."            correct
auto-detect:            detected th (0.17) -> "เดี๋ยวนั้นไม่มี inline"
```

It also costs 700–2400 ms extra per utterance. Auto-detection trades a working English path for a
coin-flip. **Hindi needs an explicit setting.** A per-request `language` field already exists in
`orbit-transcribe.py` (`req.get("language", "en")`) and the daemon simply never sends it —
`transcribe.rs:131` builds `{"wav": ...}` and nothing else. Half the wiring is done.

---

## 3. Intent matching: route Hindi to the LLM, and do not add Devanagari anchors

### Qwen2.5-3B is the strong link

`orbit-understand.py`, unchanged — same grammar, same prompt, driven as the real sidecar:

| input | correct | mean |
|---|---|---|
| Devanagari (ground truth) | **19 / 20** | 3031 ms |
| **Devanagari, actual Vosk-hi output** | **17 / 20** | **2185 ms** |
| Romanised Hinglish | 15 / 20 | 1701 ms |

The middle row is the real end-to-end number: Vosk's actual transcripts, errors and all, into the
unmodified LLM tier. 17 of 20, at a latency comparable to today's Whisper fallback. The grammar means it
can still only emit intent ids that exist in `INTENTS`, so nothing new is reachable.

**Keep it in Devanagari.** Romanised Hinglish is materially worse (15/20 vs 19/20) and fails in the
dangerous direction — `gaana rok do` (stop the song) → `media.play`, `badi light band kar do` (off) →
`relay.main.on`. Devanagari is both more accurate *and* what Vosk natively emits, so there is no
transliteration step to write.

**One consistent semantic failure, in all three variants:** `बत्ती बुझा दो` → `relay.main.on`. The verb
बुझा (extinguish) is read as "on". This is a model limitation, not an ASR error — it failed on
ground-truth Devanagari too. A 3B model does not reliably know the less common Hindi light verbs
(जला / बुझा). Adding those two verbs to the `SYSTEM` prompt's gloss list is the obvious cheap fix and is
untested.

Also worth noting: the **first** LLM call after load took 20.7 s (cold prompt cache); subsequent calls
settled at 1.0–5.4 s. The existing warm-up in `understand.rs` already covers this.

### Devanagari anchors in `intent.rs` would be actively unsafe

Good news first: **Devanagari is safe input to the matcher as it stands.** It matches nothing, so it
refuses cleanly and falls through to the LLM — exactly the behaviour wanted.

```
$ orbitctl match "छत का बल्ब बंद कर दीजिए"
  would NOT run: did not match any known command
```

The temptation is therefore to add Hindi anchors. **Do not**, at least not before fixing `similar()`.

`similar()` computes its edit budget from `target.len()` — which is **bytes** — while `distance()`
operates on **chars**. Devanagari is 3 bytes per char in UTF-8, so every Hindi anchor gets a budget
roughly triple what the design intends:

| anchor | bytes | chars | budget given | budget the design intends |
|---|---|---|---|---|
| `off` | 3 | 3 | 0 | 0 |
| `बंद` (off) | 9 | 3 | **2** | 0 |
| `ऑन` (on) | 6 | 2 | **1** | 0 |
| `पंखा` (fan) | 12 | 4 | **2** | 1 |

Over a 48-word realistic Hindi command vocabulary this produces **99 collisions**, of which 97 disappear
if the budget counts chars. The worst:

```
similar(ऑन  "ON",     ऑफ  "OFF")    = true    char distance 1, budget 1
similar(जला "ON",     हरा "green")   = true    char distance 2, budget 2
similar(जला "ON",     नीला "blue")   = true
similar(तेज "faster", तीन "three")   = true
similar(रोक "stop",   लॉक "lock")    = true
similar(क्या "what?", दीया "lamp")    = true
```

The Devanagari words for **on and off are interchangeable** under the current budget. Adding Hindi
anchors to a `Risk::Hardware` intent without changing `similar()` first would reintroduce the
off-becomes-on failure by construction, and the `spoken_for` rule would not catch it.

**Recommendation: no Devanagari anchors.** Route Hindi straight to the LLM. That skips the fast path, but
the fast path's value was never latency for its own sake — it was avoiding a 2 s LLM call for common
phrasings — and 2.2 s measured is what today's Whisper fallback already costs. If Hindi anchors are ever
wanted, `similar()`'s budget must count `target.chars().count()` first, and that is a one-line change
with 359 existing tests to confirm it does not move English behaviour.

---

## 4. Output: nearly free, and it works

Three Hindi voices exist at `rhasspy/piper-voices` under `hi/hi_IN/`, all `medium`, all ~63 MB — the same
size and shape as the `en_GB-alba-medium` already in use (22.05 kHz, espeak phonemes). Drop-in.

| voice | speaker | dataset | licence |
|---|---|---|---|
| `hi_IN-rohan-medium` | male | IITM IndicTTS Hindi Mono Male | IITM IndicTTS licence |
| `hi_IN-pratham-medium` | male | AI4Bharat indicnlp | CC BY-**NC**-SA 4.0 |
| `hi_IN-priyamvada-medium` | female | AI4Bharat indicnlp | CC BY-**NC**-SA 4.0 |

Two of the three are non-commercial; irrelevant for a personal assistant, worth knowing before anything
ships. `rohan` was evaluated as the primary (male, matches the single-voice setup, and it is finetuned
from the US English `lessac` voice, which was expected to help loanwords).

**Speed, rendered to file — never played:**

| | load | RTF | speed |
|---|---|---|---|
| `hi_IN-rohan-medium` | 2132 ms | 0.091–0.140 | **7–11x realtime** |
| `hi_IN-priyamvada-medium` | 3456 ms | 0.138–0.152 | 6.6–7.2x realtime |
| `en_GB-alba-medium` (today, from its docstring) | 3200 ms | ~0.14 | ~7x realtime |

Same class as the current voice. All clips had healthy level (RMS 5450–9590 on s16, i.e. about −15 to
−11 dBFS) and plausible durations — this is real speech, not silence or noise.

**Verified by transcribing the rendered audio back** with `vosk-model-small-hi-0.22` (no playback):

```
spoke: फोन की बैटरी 82 प्रतिशत है, चार्ज हो रही है
heard: फोन की बैटरी बयासी प्रतिशत है चार्ज हो रही है      ✓ (82 -> बयासी, as spoken)

spoke: अभी 2 बजकर 32 मिनट हैं
heard: अभी दो बजकर बत्तीस मिनट हैं                        ✓

spoke: माफ़ कीजिए, मैं समझ नहीं पाया
heard: माफ कीजिए मैं समझ नहीं पाया                        ✓ (nuqta dropped by the ASR)

spoke: पंखा तीसरी स्पीड पर है
heard: पंखा तीसरी स्पीड पर है                             ✓ exact
```

Pure Hindi replies round-trip essentially verbatim through both voices. The output half of this feature
is, in practice, done as soon as the reply strings are translated.

**Numbers and times come out correctly for free.** espeak-ng's Hindi front end reads digits with Hindi
number words, so `format!("fan speed {n}")`-style templates need no numeric special-casing:

```
82     -> bəjˈaːsi          (bayaasi, 82)
3      -> tˈiːn             (teen, 3)
14:32  -> cˈɔːdəh bˈatːis   (chaudah battis, fourteen thirty-two)
```

**The one real trap: reply text must be written in Devanagari, not romanised.** espeak-ng auto-switches
language on Latin script inside a Hindi voice, so an untranslated English reply is phonemised by
*English* rules and rendered by a Hindi acoustic model — the worst of both:

```
$ espeak-ng -v hi -q --ipa "main light on"
(en)mˈeɪn lˈaɪt ˈɒn(hi)          # switched to English mid-utterance
```

Measured end to end, English reply strings through the Hindi voice come back mangled:

```
spoke: "phone battery 82 percent, charging"
heard: स्वर्ण बताई बयासी परसेंट जिन        (rohan)
heard: फोन बैटरी बयासी पसंद शादी          (priyamvada)   — "charging" -> शादी, "wedding"
```

So swapping the voice without translating `mod.rs`'s reply templates produces confident gibberish. The
templates are the work, not the voice.

**`Speaker::ack()` needs nothing.** It plays the generated two-note chime, not a word, so the wake
acknowledgement is already language-neutral — as the task noted, and it holds.

---

## 5. What is already in `~/orbit-references/`

Two things bear directly on this, both found rather than assumed:

* **`wyoming-faster-whisper/wyoming_faster_whisper/qwen3_asr_handler.py` — the best long-term option, with
  a working reference implementation already on disk.** Qwen3-ASR is a speech LLM with an ONNX export;
  the handler carries a hand-written greedy decode loop, a forced-language suffix that **explicitly lists
  Hindi** (`"hi": "Hindi"` in `_LANGUAGE_NAMES`), and free-form context biasing in the system turn — so
  the command vocabulary could bias Hindi decoding the way `BIAS_PROMPT` biases English, which is exactly
  what is missing today. Its own notes give the cost: the int4 merged decoder is 785 MB on disk and
  **1.55 GB peak RSS**, with prompt-KV reuse taking a 3.2 s command from 3.42 s to 2.20 s on a Pi 5.
  Nothing was downloaded — on a 15 GB machine already several GB into zram, adding a 1.55 GB resident
  model alongside Qwen2.5-3B is not a casual experiment.
* **`wyoming-faster-whisper/tests/test_funasr.py` — rules out SenseVoice.** That repo's own tests document
  SenseVoiceSmall as supporting exactly five languages (zh, yue, en, ja, ko) and keep other languages as
  a *garbled-output* fixture. **Hindi is not supported.** Worth recording so nobody re-derives it.

`willow`, `openWakeWord`, `hyperhdr`, `mutter`, `wled`, `gsconnect` have nothing Hindi-specific.

---

## 6. Wake word: a different problem, and say so

**This is an accent question, not a Hindi one.** openWakeWord is trained on a phrase's acoustics, not on
a language. "Hey Orbit" is an English phrase either way, and nothing about supporting Hindi commands
changes what the wake model has to detect. Hindi input and wake-word accent robustness are independent —
they can be done in either order.

What can be said about the model currently training: its positives come from `libritts_r`, whose 904
speakers are the LibriTTS-R corpus, i.e. **US English read speech with no Indian-accented data**. The
script is explicit that *"diversity is the whole game here"*, and 904 speakers is real diversity — of US
English. Whether Rohit's "Hey Orbit" lands inside that distribution is **untested and untestable right
now**: training had not yet emitted an ONNX file (`models/hey_orbit/` held only feature `.npy` files),
and the real answer needs the user to speak into the muted microphone. Do not let anyone report a number
for this.

One cheap lever if it turns out to be a problem. The Hindi Piper voices will read Latin-script text with
English phonemes and a Hindi acoustic model, which is a crude Indian-accented-English generator — and it
is intelligible, checked by rendering and transcribing back:

```
"hey orbit" via hi_IN-rohan-medium       -> Whisper base en: "Hey Orbit!"
"hey orbit" via hi_IN-priyamvada-medium  -> Whisper base en: "He orbit."
"hey orbit" via en_GB-alba-medium        -> Whisper base en: "He orbit."
```

Two extra speakers against 904 is a rounding error on its own, but generating a slice of positives from
`hi_IN-*` voices costs one loop in `train-wake-word.py` and adds timbre the corpus does not contain. Only
worth doing if real-voice testing shows a miss rate. Piper publishes no `en_IN` voice, so this is the
only Indian-accented source available locally.

---

## 7. The test corpus

18 Hindi/Hinglish utterances plus 2 English controls, chosen to cover the intents a bilingual user would
actually reach for, and weighted toward **code-switching**, which is the real use case — an Indian user
says "light on kar do", not "प्रकाश प्रज्वलित करो".

| id | said | gloss | expected |
|---|---|---|---|
| h01 | लाइट ऑन कर दो | light on kar do | `relay.main.on` |
| h02 | बड़ी लाइट बंद कर दो | badi light band kar do | `relay.main.off` |
| h03 | फैन तेज़ कर दो | fan tez kar do | `fan.speed` up |
| h04 | फैन की स्पीड तीन कर दो | fan ki speed teen kar do | `fan.speed(3)` |
| h05 | पंखा बंद करो | pankha band karo | `fan.speed(0)` |
| h06 | नाइट लैंप जला दो | night lamp jala do | `relay.night.on` |
| h07 | बत्ती बुझा दो | batti bujha do | `relay.main.off` |
| h08 | गाना रोक दो | gaana rok do | `media.pause` |
| h09 | अगला गाना बजाओ | agla gaana bajao | `media.next` |
| h10 | क्या लाइट ऑन है | kya light on hai | `query.light` |
| h11 | कितनी बैटरी बची है | kitni battery bachi hai | `query.battery` |
| h12 | टाइम क्या हुआ है | time kya hua hai | `query.time` |
| h13 | स्ट्रिप को नीला कर दो | strip ko neela kar do | `lights.colour(blue)` |
| h14 | लैपटॉप लॉक कर दो | laptop lock kar do | `lock` |
| h15 | मूवी मोड लगा दो | movie mode laga do | `profile(movie)` |
| h16 | यहाँ बहुत अंधेरा है, लाइट जला दो ना | yahan bahut andhera hai, light jala do na | `relay.main.on` |
| h17 | छत का बल्ब बंद कर दीजिए | chhat ka bulb band kar dijiye | `relay.main.off` |
| h18 | पंखा धीमा कर दो | pankha dheema kar do | `fan.speed` down |
| e01 | turn on the main light | (English control) | `relay.main.on` |
| e02 | turn off the night light | (English control) | `relay.night.off` |

h16 is the "it's too dark in here" case `orbit-understand.py` was built for, in Hindi. h10 is the
question-that-looks-like-a-command case. h07 is the one both Vosk and Qwen get wrong, in opposite ways.

---

## 8. Recommendation

### Works today with no change

Nothing in Hindi. English commands work and must keep working — which is the main constraint on
everything below, and the reason auto-detection is rejected.

### Do first, regardless of whether Hindi ships — safety, 1–2 h

Not a Hindi feature. This is closing §1, which is live now: the user asked about Hindi, so the user will
speak Hindi at the current pipeline.

1. **Cap the Whisper request.** A 23 s transcription has no legitimate outcome. A timeout, plus a
   collapsed-repetition check on the returned text (the same phrase three or more times is not speech),
   kills both the 23 s loop and the hallucinated `fan speed one. fan speed one.` in one go.
2. **Fix `is_question` for clause-final particles.** Add a check for `kya`/`क्या` (and `hai`/`है` +
   `kya`) anywhere in the utterance, not just first-word. One function, directly testable, and it stops
   a Hindi question switching a mains relay on.
3. Optional but cheap: refuse a transcript that is **exactly** a `BIAS_PROMPT` phrase repeated, since
   that is the signature of the bias prompt hallucinating rather than of someone speaking.

### Cheap to add, and buys the whole feature — ~1 day

An explicit language setting, no auto-detection.

* `~/.config/orbit/voice.json` → `{"language": "hi"}`, defaulting to `en`. Auto-detection is a measured
  regression for English (§2) and must not be the default.
* When `hi`: point `ORBIT_VOSK_MODEL` at `vosk-model-small-hi-0.22` (already downloaded). Costs nothing —
  RTF 0.218 vs 0.222.
* **Skip the anchor matcher entirely** and route the Devanagari transcript to `orbit-understand.py`. No
  Devanagari anchors (§3). Measured end to end: **17/20 intents, ~2.2 s**, versus today's 0/18-and-fires-
  the-wrong-relay.
* Send `language` on the Whisper request for the fallback path — the sidecar already accepts it
  (`req.get("language", "en")`); `transcribe.rs:131` just needs to include it.
* Swap `ORBIT_PIPER_MODEL` to `hi_IN-rohan-medium` (downloaded) and **translate the reply templates in
  `mod.rs` into Devanagari**. This is the bulk of the day's work, and the trap is that leaving them in
  Latin script produces confident gibberish (§4). Numbers and times need no special-casing.
* Add जला / बुझा to `orbit-understand.py`'s prompt gloss and prefer पंखा over फैन in any documentation —
  the two known failure modes (§2, §3), both untested fixes.

That yields a working Hindi/Hinglish assistant on the models already on disk, with English untouched
behind the default setting.

### Not worth it now

* **Whisper `small` for Hindi** — 6.1 s per utterance and *worse* Devanagari than Vosk at 1/30th the cost.
* **Whisper `small` + `language="en"` as a translator** — clever, 4–16 s, still inverts बुझा.
* **Auto-detection** — 14/20 language accuracy, +0.7–2.4 s, and it breaks working English.
* **Devanagari anchors in `intent.rs`** — 99 collisions, on/off interchangeable, until `similar()`
  counts chars. A one-line fix guarded by 359 tests, then reconsider; the LLM route makes it unnecessary.
* **Qwen3-ASR** — the right long-term answer (§5), and a 1.55 GB resident model is a real project on a
  machine that has already OOM-killed the user's editor once today.
* **`vosk-model-hi-0.22`** (1.5 GB, WER 14.9 vs 20.9) — the large model would help, but the small one is
  already at 16/18 on this corpus; revisit only after real-voice testing says the small one is the limit.

### What needs the user

* Real-voice Hindi and Hinglish, via `orbitctl mic record --keep` then `tools/orbit-asr-compare.py`. Every
  input number above is on synthesised speech (§0).
* Whether "Hey Orbit" in their accent triggers the wake model, once it has finished training (§6).
* A taste decision the investigation cannot make: should replies be **pure Hindi** ("पंखा तीसरी स्पीड पर
  है") or **Hinglish in Devanagari** ("फैन स्पीड 3")? Both render and round-trip correctly; pure Hindi
  round-trips more reliably, Hinglish is closer to how the commands are actually spoken.

---

# Appendix, 2026-08-31 — `Whisper-Hindi2Hinglish-Swift` measured (backlog #69)

The question #69 asks is narrow and it has a clean answer. **The candidate does what it claims: it
writes Hinglish in Latin script, at whisper-base cost, without breaking English.** On identical audio
it lands more correct intents than either recogniser in the pipeline today, and — the number that
matters more — it produces **one** wrong-intent match where the current Whisper fallback produces
seven.

What it does *not* do is stream, so it cannot move anything onto the fast path. See §A5.

## A0. Conditions, and what to distrust

Same posture as §0: no audio was played, `~/.config/orbit/speak.json` stayed `enabled:false`, the wake
mic stayed muted, and no `VoiceCommand` was ever sent. Every matcher verdict below comes from
`orbitctl match`, which is a dry run.

* **All 20 corpus utterances are synthesised.** 16 Hinglish written in Devanagari with the English
  loanwords also in Devanagari (Piper `hi_IN-rohan-medium`), 4 English controls (Piper
  `en_GB-alba-medium`), all resampled to 16 kHz mono s16le. Clean, studio-paced, no room noise. This
  flatters every recogniser and it flatters the small ones most.
* **Three utterances are real** — `~/orbit-references/mic-samples/room-{a,b,c}-raw.wav`, the user's own
  voice through the actual ESP microphone, 20–25 s each. These are the only honest audio in the set and
  they are the one place the candidate loses. Their reference text is unknown, so they are reported, not
  scored.
* **The machine was thrashing.** The wake-word trainer was running throughout at load 6–9 with swap at
  ~10.8 GB, so every absolute latency here is inflated. Comparisons between models are still sound —
  they ran sequentially, one model in memory at a time, on the same audio, under the same load — but do
  not read "2.07 s" as the number a quiet machine would produce. On a quiet machine §2 measured the same
  `base` int8 at ~1.9 s, and Swift is the same architecture.
* **The installed `orbitctl` is the binary at `~/.local/bin/orbitctl` (2026-08-31 13:24).** It already
  contains the partial Devanagari anchors, so the Vosk baseline below is scored *with* them, not
  against a pre-Devanagari matcher.

Harness: `tools/eval-hinglish-asr.py` (`corpus`, `whisper`, `vosk`, `rematch`, `table`). Results and
audio in `~/orbit-references/hindi-eval/`.

**One harness bug, found and fixed mid-run, and worth knowing about:** `orbitctl match` prints `(67%)`
for most intents but `(100%, number 3)` when the intent carries a slot. The first regex required the
`%` to be followed immediately by `)`, so *every fan-speed command was recorded as a refusal*. It made
the pipeline look worse than it is — `set the fan speed to three` matches at 100% and always did. The
fix is in `MATCH_RE`, and `rematch` re-scores stored transcripts without reloading a model.

## A1. Conversion

`Oriserve/Whisper-Hindi2Hinglish-Swift` publishes no CTranslate2 build, and `config.json` confirms it
is whisper-base unmodified — `d_model` 512, 6 encoder and 6 decoder layers, 80 mel bins, vocab 51865.
So it converts like any other Whisper checkpoint:

    hf download Oriserve/Whisper-Hindi2Hinglish-Swift --local-dir ~/orbit-references/hf-swift \
        --exclude "audios/*"
    ct2-transformers-converter --model ~/orbit-references/hf-swift \
        --output_dir ~/orbit-references/ct2-hinglish-swift-int8 --quantization int8 \
        --copy_files tokenizer.json preprocessor_config.json

283 MB of fp32 safetensors in, **78 MB of int8 out** — smaller on disk than Systran's
`faster-whisper-base` (142 MB) because that one ships several quantisations. `transformers` had to be
installed first (`pip install --user transformers`, 5.16.1); the converter is unusable without it.

Decoded with the production settings from `orbit-transcribe.py`: `language="en"`, `beam_size=5`,
`vad_filter=True`, and the same bias prompt.

## A2. The measured table

Latency is per utterance, wall clock, including the CTranslate2 call and nothing else. The three
recognisers were run in three separate processes, sequentially, so `peak_rss` is a whole-process peak
(Python plus CTranslate2 plus the model), not a model footprint.

| | Vosk en+hi (current fast path) | whisper `base` int8 (current fallback) | **Hinglish-Swift int8** |
|---|---|---|---|
| model load | 5933 ms (both) | 1745 ms | 1675 ms |
| median / utterance | **57 ms to finalise** (0.47x realtime streaming) | 1999 ms | 2068 ms |
| mean / utterance | — | 2340 ms | 2071 ms |
| min – max | 18–204 ms finalise | 1690–8035 ms | 1563–2773 ms |
| peak process RSS | ~300 MB (§2, both models) | 1048 MB | **903 MB** |
| on-disk | 68 + 79 MB | 142 MB | 78 MB |
| Hinglish + English, correct intent | 8 / 20 | 9 / 20 | **17 / 20** ¹ |
| **wrong intent at ≥60%** | 3 | **7** | **1** ¹ |
| refused | 9 | 4 | 2 ¹ |
| English controls | 4 / 4 | 4 / 4 | **4 / 4** |

¹ Swift's raw transcripts score 11 correct / 1 wrong / 8 refused. The 17/1/2 column is with the
25-word romanisation lexicon of §A4 applied before the matcher, which is the change the candidate
exists to enable. Both numbers are in §A3.

### Per utterance, verbatim

`—` means the matcher refused. Bold marks a wrong intent that would nonetheless have fired.

| id | said (gloss) | expected | Vosk (best of two lanes) | whisper `base` | **Swift** |
|---|---|---|---|---|---|
| h01 | light on kar do | `relay.main.on` | `light on got though` → main.on 67% ✓ | `Light on cardo.` → main.on 67% ✓ | `Light on kar do.` → main.on 67% ✓ |
| h02 | main light band kar do | `relay.main.off` | `main lied been the car door` → — | `Turn on the main light.` → **main.on 100%** | `Main light band kar do.` → — (ambiguous) |
| h03 | kya lights on hai | `query.light` | `yeah lights on head` → **main.on 67%** | `Get lights on here.` → **main.on 67%** | `Kya lights on hai?` → — (50%) |
| h04 | phone ki battery kitne percent hai | `query.battery` | `phone keypad t get near per head` → — | `The battery of the phone is so much better.` → battery 100% ✓ | `Phone ki battery kitne percent hai?` → battery 100% ✓ |
| h05 | pankha tez karo | fan speed up | `been cut this scuttle` → — | `Turn on the fan speed.` → — | `Pankha tez karo.` → — |
| h06 | fan ki speed teen kar do | `fan.speed(3)` | `thank you speed the car door` → — | `Change the speed of the fan.` → **battery 100%** | `Fan ki speed tin kar do.` → — (50%) |
| h07 | pankha band kar do | `fan.speed(0)` | `been carbon the candle` → — | `Turn off the fan.` → — | `Pankha band kar do.` → — |
| h08 | night lamp on kar do | `relay.night.on` | `night lab on car though` → **main.on 67%** | `The light is on, turn on.` → **query.light 100%** | `Night lamp on kar do.` → night.on 100% ✓ |
| h09 | night light off kar do | `relay.night.off` | `night light off guard though` → night.off 100% ✓ | `Switch off the light.` → **lights.off 100%** | `Night light off kar do.` → night.off 100% ✓ |
| h10 | music pause kar do | `media.pause` | `new the car though` → — | `Music pause corridor.` → pause 100% ✓ | `Music pause kar do.` → pause 100% ✓ |
| h11 | agla gaana bajao | `media.next` | `i'd like gonna buzzell` → — | `Ad lagana bajau.` → — | `Adla gaana bachao.` → — |
| h12 | strip ko neela kar do | `lights.colour(blue)` | `step gunilla can do` → **pause 100%** | `Step with nila cardo.` → **pause 100%** | `Step ko nila kar do.` → **pause 100%** |
| h13 | laptop lock kar do | `lock` | `laptop lock and though` → lock 100% ✓ | `Let top lock it.` → **pause 100%** | `Laptop lock ardon.` → lock 100% ✓ |
| h14 | movie mode laga do | `profile(movie)` | `movie more delgado` → profile 100% ✓ | `movie mode lagato.` → profile 100% ✓ | `Movie mode laga do.` → profile 100% ✓ |
| h15 | time kya hua hai | `query.time` | `dion girl who are hit` → — | `What is the time?` → time 100% ✓ | `Time kya hua hai?` → — (50%) |
| h16 | pankha kitne par chal raha hai | `query.fan` | `bangkok it the neighbor tell her hit` → — | `How many times are you driving?` → — | `Pan kha kitne par chal raha hai?` → — |
| e01 | turn on the main light | `relay.main.on` | ✓ 100% | ✓ 100% | ✓ 100% |
| e02 | turn off the main light | `relay.main.off` | ✓ 100% | ✓ 100% | ✓ 100% |
| e03 | what is the battery at | `query.battery` | ✓ 100% | ✓ 100% | ✓ 100% |
| e04 | set the fan speed to three | `fan.speed(3)` | `set the fan be to three` → ✓ 100%, number 3 | ✓ 100%, number 3 | `Set the fan speed to 3.` → ✓ 100%, number 3 |

Real audio, the user's own voice, 20–25 s each, reported not scored:

| id | Vosk | whisper `base` | Swift |
|---|---|---|---|
| r01 | `hello hey when of public and why they get a date that the my` | `Hello. Hi.` | `Hello.` |
| r02 | `with eating narrative that that minute huh hello my name is …` | `So, we are visiting the portal. We have been visiting the portal…` | `Visiting card hota hai das minute.` |
| r03 | `hello can you please turn on the nightly when they're done o…` → **night.on 67%** | *(empty)* | `off.` |

## A3. What the numbers say

**The Latin-script claim is true, and it is the whole story.** 14 of 16 Hinglish utterances came back
essentially verbatim in romanised Hinglish — `Phone ki battery kitne percent hai?`, `Pankha band kar
do.`, `Kya lights on hai?`, `Time kya hua hai?`. That is the same near-verbatim quality §2 found in
Vosk's Hindi lane, in a script the matcher can actually tokenise. The two failures are mild
(`agla`→`Adla`, `strip`→`Step`, and `pankha` split as `Pan kha`).

**It is much safer than the fallback it would replace, and this is the strongest finding.** Whisper
`base` does not transcribe Hinglish, it *translates* it, and it translates confidently and sometimes
backwards. `मेन लाइट बंद कर दो` — "turn the main light off" — came back as **"Turn on the main light."**
and matched `relay.main.on` at **100%**. That is a mains relay firing in the opposite direction to the
instruction, at the matcher's top score, with nothing in the pipeline positioned to catch it. Seven of
sixteen Hinglish utterances produced a wrong intent that would have fired. Swift produces one, and its
failure mode is a refusal instead: on the same audio it writes `Main light band kar do.`, which the
matcher declines as ambiguous. **A refusal is a recoverable outcome; a 100%-confident inversion is not.**

**English does not regress.** All four synthetic controls transcribe correctly and match at 100%,
identical to stock `base`, and `Set the fan speed to 3.` even normalises the numeral. This was a hard
requirement and it is met — on synthetic audio.

**Latency is a wash, as #69 predicted.** 2068 ms median against 1999 ms for stock `base` — same
architecture, ~3.5% apart, inside the noise of a thrashing machine. Swift's *worst* case is much better
(2773 ms vs 8035 ms), and its mean is lower (2071 vs 2340) because it does not wander. Peak RSS is
*lower* than stock `base`, 903 MB against 1048 MB, and well under the 2 GB ceiling.

**Where it loses is real audio, and it loses clearly.** On the three ESP-microphone recordings Swift
returns almost nothing — `Hello.`, `off.` — where Vosk found the actual command in `room-c`
(`can you please turn on the nightly…`, matching `relay.night.on` at 67%). Stock `base` is no better
(it returned an empty string for the same clip), so this is a Whisper-family weakness on long, noisy,
mostly-silent captures rather than something the fine-tune introduced — but it means **nothing here
proves the candidate works on the user's actual voice.** One point in its favour on that audio: `room-b`
came back as `Visiting card hota hai das minute.`, which is Hinglish and plausible, where `base` wrote
`we are visiting the portal`. Ordinary Whisper hallucination-under-silence, both of them.

**And one hazard that belongs to the matcher, not to any model.** All three recognisers heard
`strip` as `step`, and `step` reaches `stop` by edit distance, so `strip ko neela kar do` matched
`media.pause` at **100%** in all three columns. That is a fuzzy collision in `intent.rs` — it will
misfire on English too ("set the strip to blue" mis-heard once) and it is worth barring `step` from
reaching `stop` the way `right` is already barred from reaching `night`.

## A4. The change that actually converts this into intents

Swift's eight raw refusals are not accuracy failures. Probing the installed matcher directly shows
exactly what is missing, and it is a short list of *romanised* words in the existing ASCII anchor
groups:

    Main light band kar do.          would NOT run: ambiguous
    main light off kar do            would run: relay.main.off (100%)      <- only "band" is missing
    Kya lights on hai?               matched 'query.light' only partially (50%)
    Pankha band kar do.              did not match any known command       <- "pankha" is only Devanagari
    Time kya hua hai?                matched 'query.time' only partially (50%)
    Fan ki speed teen kar do.        matched 'query.fan' only partially (50%)  <- "teen" is not parsed as 3

Three separate gaps, and they need three different fixes:

1. **Romanised anchors** — `band`/`bandh`/`bujha` in the off groups, `chalu`/`jala` in the on groups,
   `pankha` alongside `पंखा`, `tez`/`dheema` for fan speed, `kya`/`hai`/`hain`/`kitne` in the query
   groups, `agla`/`gaana` for media, `neela`/`laal`/`hara` for colour. All ASCII, so `tokenise` and
   `similar()` behave exactly as they do for English — none of the virama and byte-budget traps §3
   records for Devanagari.
2. **Hindi number words** in the slot parser — `ek do teen char paanch`. `fan ki speed teen kar do`
   already hits both anchor groups; it is dropped only for want of a number.
3. **Two missing intents**, unrelated to Hindi: relative fan speed (`pankha tez karo` → faster,
   `pankha band karo` → speed 0). There is nothing for "fan faster" to match in any language.

Simulated as a 25-word lexicon applied to the transcript *before* the matcher — a cheap way to measure
the ceiling without touching `intent.rs`, which is under concurrent edit — Swift goes from 11/1/8 to
**17 correct, 1 wrong, 2 refused**, with English untouched. The two remaining refusals are the missing
relative-fan intents; the one wrong is `step`→`stop`.

Whether that lexicon is the right *implementation* is a separate question, and probably not: anchors in
`intent.rs` are the honest place for it, because a pre-matcher rewrite has to be careful in ways
anchors do not. The simulation already tripped over one: Hindi `do` means "two" and English `do` is a
filler in half the commands, so mapping it turned `movie mode laga do` into `movie mode laga 2`. It
still matched, but that is luck. **`band` needs the same caution as an anchor** — it is a real English
noun, and it wants a `spoken_for`-style guard so it cannot be reached by edit distance from `bend`,
`bond` or `band` in a music sense.

## A5. Recommendation

**Replace the Whisper fallback with `Whisper-Hindi2Hinglish-Swift`, and add the romanised anchors.**
Not "add as a third streaming model" — it cannot stream, and that limit is worth stating plainly.

Why replace rather than add:

* It is a **strict safety improvement over what is there now**: one wrong intent against seven, and
  the seven include a 100%-confidence mains inversion. If nothing else in this appendix is acted on,
  that one comparison is enough on its own.
* It costs **nothing**: same architecture, same latency to within noise, *less* memory, *less* disk. It
  is a drop-in `ORBIT_WHISPER_MODEL` path change to `~/orbit-references/ct2-hinglish-swift-int8`.
* Its output is **matchable**, which is what #69 was actually asking. Latin script means the anchor
  work is ordinary ASCII anchor work, and §3's argument against Devanagari anchors does not apply to
  it at all.
* Nothing English gets worse in the corpus, and the anchor additions are additive.

**Why this does not move Hinglish onto the fast path, and should not be sold as if it did.** Whisper is
not an online decoder. It has no partial results, it cannot start before the recording ends, and it
always processes a 30 s window — the fixed ~1.9–2.1 s is the cost of *existing*, not of the audio. So
the arithmetic for a Hinglish command becomes ~2.1 s through Swift plus a ~0 s anchor hit, against
~2.2 s through Qwen today. **That is a wash on latency.** What actually changes is reliability and
explainability: the answer comes from a deterministic matcher with a score in the audit trail instead
of a 3B model's judgement, and the transcript is legible to the user when it goes wrong.

The ~0.4 s path stays out of reach until a *streaming* recogniser produces Latin-script Hinglish.
Vosk's Hindi lane already produces the right words at 0.227x realtime and 57 ms to finalise — it is
only in the wrong script. **The cheapest real win on the fast path is still transliterating Vosk's
Devanagari output to Latin before the matcher, not this model.** Swift is the evidence that a
Latin-script anchor set is the right target; it is not itself the fast path. That is worth its own
backlog entry.

Suggested order, by value per hour:

1. Bar `step` from reaching `stop` in `similar()` — an existing English misfire, found by accident here.
2. Point `ORBIT_WHISPER_MODEL` at the converted Swift model. One config change, replaces the worst
   failure mode measured in this document.
3. Add the romanised anchors of §A4.1 and the Hindi numerals of §A4.2, with a `spoken_for` guard on
   `band`.
4. Add the relative fan-speed intents (§A4.3).
5. Then, separately, evaluate Devanagari→Latin transliteration of the Vosk Hindi lane, which is the
   only route to the 0.4 s path.

## A6. Not tested, and why

* **`Whisper-Hindi2Hinglish-Prime` was not measured, deliberately.** It is not "a larger sibling" in
  the sense #69 assumed — its `model.safetensors` is **6.17 GB across two shards**, i.e. a
  **whisper-large-v3** fine-tune at 1.55B parameters, twenty times Swift. Two hard limits, either one
  sufficient: the download alone exceeds the 4 GB budget for this evaluation, and
  `ct2-transformers-converter` has to hold the whole fp32 checkpoint in memory, ~6.5 GB, against
  ~3.2 GB available with the wake-word trainer resident. Pushing that into a machine already carrying
  10.8 GB of swap is how the user's editor got OOM-killed earlier today, so it was not attempted. It is
  worth revisiting **only** on a quiet machine, and even then the int8 result is ~1.6 GB resident and
  several times Swift's latency — which for a *fallback* whose whole job is to be more accurate than
  the fast path may still be acceptable. Unmeasured either way.
* **The user's real voice speaking Hinglish.** Every Hinglish number here is Piper's `hi_IN-rohan`
  voice. The three real recordings are English, and they are exactly where Swift performed worst, which
  is the strongest argument for not treating §A2 as settled. `orbitctl mic record --keep` plus
  `tools/eval-hinglish-asr.py rematch` is the follow-up.
* **Latency on a quiet machine.** Load 6–9 and heavy swap throughout. The relative comparison holds;
  the absolute numbers are pessimistic across the board.
* **The anchor additions themselves**, which were simulated as a pre-matcher lexicon rather than
  implemented — `daemon/src/voice/` was under concurrent edit and untouched.
* **Whether Swift's `language=` should be `en` or `hi`.** Only `en` was measured, matching production.
  Its `generation_config.json` leaves the language slot free, so `hi` may behave differently; one run,
  never done.
