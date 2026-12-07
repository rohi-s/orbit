#!/usr/bin/env python3
"""Record real "Hey Orbit" samples on the hub's own microphone.

Why this exists: `hey_orbit.onnx` is trained entirely on synthetic speech, and it recalls ~65% where
`hey_jarvis` — trained by upstream on a far larger and more varied corpus — recalls 0.94-0.99.
Adding Indian-accent TTS positives moved the corpus but cannot fix the real gap, which is that no
recording of the person who will actually say it has ever been in the training set.

Two things make these samples worth more than anything synthetic:

  * They come through **the deployment capture path**, byte for byte — the same `hw:0,0`, the same
    ffmpeg chain the running service uses, read out of the unit rather than copied here where it
    could drift.
  * They carry this room: its reverberation, its noise floor, this microphone's response.

`hw:0,0` is exclusive, so `orbit-wake` has to stand down while this runs. It is put back afterwards
even if you interrupt.
"""
import os, subprocess, sys, time, wave, shlex, signal

import numpy as np


def level(data):
    """Peak and RMS of a raw s16 block.

    This used `audioop`, which was removed in Python 3.13 — the version this host runs. The
    import raised only after the service had been stood down, so the failure looked like the
    recorder killing voice rather than never having started.
    """
    a = np.frombuffer(data, dtype="<i2").astype(np.float64)
    if not len(a):
        return 0, 0
    return int(np.abs(a).max()), int(np.sqrt((a ** 2).mean()))

OUT   = os.path.expanduser("~/wake-recordings")
TAKES = int(os.environ.get("TAKES", "50"))
SECS  = 2.2                      # generous: clipping the tail is what destroys a wake word sample
SR    = 16000
UNIT  = "orbit-wake.service"


# Every take is told where to stand and how to say it.
#
# The first corpus was recorded without this and every one of the 47 takes came out close-mic:
# median SNR 15.6 dB with almost no spread. The model learned that, and in use it recognised the
# wake word only when spoken directly into the microphone — about one try in four from a normal
# seated position. The instruction "vary it: near and far" was printed once at the start and did
# nothing, because by take six nobody remembers it.
#
# Naming a position per take is the fix. The distribution is deliberately weighted toward where the
# wake word is actually said: most of the time, sitting at the desk.
PROMPTS = [
    "at your desk, normal voice",
    "at your desk, normal voice",
    "at your desk, normal voice",
    "at your desk, quietly",
    "at your desk, quickly - rush it",
    "leaning back in the chair",
    "standing beside the desk",
    "across the room",
    "across the room, louder",
    "turned away from the mic",
]

def live_filter():
    """The filter the service is actually running, not the stale default inside wake.py.

    wake.py's own default still names `afftdn` and `dynaudnorm`; both were measured to be actively
    harmful on a live stream and removed in the unit. Reading the unit is the only way to be sure the
    training audio matches the inference audio.
    """
    out = subprocess.run(["systemctl", "show", UNIT, "-p", "Environment"],
                         capture_output=True, text=True).stdout
    # shlex.split, not str.split: systemd quotes any value containing a shell metacharacter, and this
    # filter contains a pipe (`pan=mono|c0=c0`). A plain split hands back a token beginning with a
    # double quote, so `startswith("ORBIT_FILTER=")` never matched and this script refused to run at
    # all — silently, and only after it had been asked to record.
    for tok in shlex.split(out.partition("=")[2]):
        if tok.startswith("ORBIT_FILTER="):
            return tok[len("ORBIT_FILTER="):]
    sys.exit("could not read ORBIT_FILTER from the unit — refusing to guess")


def main():
    os.makedirs(OUT, exist_ok=True)
    filt = live_filter()
    print(f"  filter : {filt}")
    print(f"  output : {OUT}")
    print(f"  takes  : {TAKES}\n")

    print(f"Stopping {UNIT} (it holds hw:0,0 exclusively) — sudo will ask for your password.")
    if subprocess.run(["sudo", "systemctl", "stop", UNIT]).returncode != 0:
        sys.exit("could not stop the wake service; not recording")

    cmd = (f"arecord -D hw:0,0 -f S16_LE -r 48000 -c 2 -t raw 2>/dev/null | "
           f"ffmpeg -loglevel error -f s16le -ar 48000 -ac 2 -i - "
           f"-af {shlex.quote(filt)} -f s16le -ar {SR} -ac 1 - 2>/dev/null")
    proc = subprocess.Popen(["bash", "-c", cmd], stdout=subprocess.PIPE)

    try:
        # One long-lived pipeline, and the first second is thrown away. The capture path emits a large
        # burst on the first read after idle which is not sound; a sample containing it is poison.
        warmup = proc.stdout.read(SR * 2)

        # What counts as "too quiet" depends on the room and the capture gain, and a constant has
        # already been wrong once: at the gain set on 2026-09-24 a real spoken command peaks around
        # 1100-1600, so the old fixed 1200 would have rejected most of a session as silent and the
        # person would have said it fifty times for nothing.
        #
        # So it is measured here, off the second that is discarded anyway. Eight times the room's own
        # RMS is comfortably above anything the room does by itself and well under speech; the
        # absolute floor is the backstop for a room quiet enough to make 8x meaningless.
        _, room = level(warmup)
        floor = max(8 * room, 500)
        print(f"  room rms {room} -> a take must peak above {floor}")

        print("\nEach take names a position. Follow it — this is the whole point of the session.\n")

        kept = 0
        peaks = []
        existing = len([f for f in os.listdir(OUT) if f.endswith(".wav")])
        # Count kept takes, not attempts. A rejected take used to `continue` through a `for` over
        # TAKES, which consumed one of them — so the message "say it again" promised a retry that
        # never happened and a 50-take session quietly returned fewer than 50 samples. The cap is
        # only so a microphone that has come unplugged cannot spin here forever.
        attempts = 0
        while kept < TAKES and attempts < TAKES * 4:
            attempts += 1
            how = PROMPTS[kept % len(PROMPTS)]
            for n in (3, 2, 1):
                print(f"\r  take {kept+1}/{TAKES}  [{how}]  in {n}… ", end="", flush=True)
                time.sleep(0.7)
            print("\r" + " " * 78 + f"\r  take {kept+1}/{TAKES}  [{how}]  SAY IT  ",
                  end="", flush=True)
            data = proc.stdout.read(int(SR * SECS) * 2)

            peak, rms = level(data)
            # A take with no speech in it is worse than a missing take: it teaches the model that
            # silence is the wake word. Rejected and retried rather than counted.
            if peak < floor:
                print(f"  too quiet (peak {peak}) — not kept, say it again")
                continue
            if peak >= 32767:
                print(f"  clipped (peak {peak}) — not kept, back off a little")
                continue

            path = os.path.join(OUT, f"real_{existing + kept:05d}.wav")
            with wave.open(path, "wb") as w:
                w.setnchannels(1); w.setsampwidth(2); w.setframerate(SR)
                w.writeframes(data)
            kept += 1
            peaks.append(peak)
            print(f"  ok   peak {peak:5d}  rms {rms:4d}   [{kept} kept]")
        print(f"\n  kept {kept} of {TAKES} in {attempts} attempts -> {OUT}")
        # The spread is the point of the session, so it is reported rather than assumed. A ratio
        # near 1 means every take sounded the same and the session has not fixed anything.
        if peaks:
            lo, hi = min(peaks), max(peaks)
            print(f"  peak range {lo}-{hi}  ({hi/max(lo,1):.1f}x spread)")
            if hi / max(lo, 1) < 3:
                print("  WARNING: under 3x. The takes are too alike - the last corpus was 1.8x and")
                print("  produced a model that only heard the wake word up close.")
        if kept < TAKES:
            print("  (stopped short: takes were rejected as too quiet or clipped)")
    finally:
        proc.send_signal(signal.SIGTERM)
        subprocess.run(["sudo", "systemctl", "start", UNIT])
        print(f"\n{UNIT} restarted.")

    total = len([f for f in os.listdir(OUT) if f.endswith(".wav")])
    print(f"{total} recordings in {OUT}")
    print("Now run, from the laptop:  orbit-train-wake")


if __name__ == "__main__":
    main()
