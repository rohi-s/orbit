#!/usr/bin/env python3
"""
orbit-ambient.py — turn what the laptop is playing into a colour.

Writes one `r g b level` line per update on stdout. Consumed by the daemon, which forwards the
colour to HyperHDR.

    orbit-ambient.py [--device @DEFAULT_MONITOR@]

CAPTURE IS RUN FROM HERE, ON PURPOSE
------------------------------------
This spawns `parec` itself rather than being fed on stdin. Two reasons, both learned the hard way:

* **`pw-record --target=<sink>.monitor` captures silence.** It connects, reports nothing wrong, and
  produces zeros forever — measured against parec on the same playing tone, 0 versus 22931. The
  monitor name is a PulseAudio-compat construct; in PipeWire the monitor is a port of the sink node
  rather than a node of its own, and `--target` neither resolves it nor complains.
* **A pipe handed over from an async parent arrives non-blocking.** When the daemon spawned parec
  and passed its output descriptor here, tokio had already set `O_NONBLOCK` on it — and because
  `dup` shares file status flags, that came along too. `stdin.read()` then returned empty
  immediately and this script exited within 400 ms, looking for all the world like parec had failed.
  Owning the subprocess sidesteps the whole class of problem.

`@DEFAULT_MONITOR@` is parec's own name for "whatever the current output is", and it **follows a
change** rather than resolving once — measured by starting parec, then switching the default sink to a
freshly created null sink: parec moved from source 50 to source 1141 on its own, no restart. So
connecting Bluetooth headphones mid-session keeps the lights reacting to what you are actually
hearing.

WHY THIS EXISTS WHEN WLED ALREADY DOES SOUND-REACTIVE
-----------------------------------------------------
WLED's AudioReactive usermod listens to the INMP441 on the PCB — it reacts to the *room*. That is
a different feature, and a worse one for a desk: it responds to typing, speech and a fan as much
as to music, and it cannot know the difference.

This reacts to what the machine is *playing*, taken from the output monitor. Nothing acoustic is
involved, so it is silent-proof: headphones in, lights still follow the music.

DESIGN CHOICES THAT MATTER
--------------------------
* **Smoothing, heavily.** This is bias lighting behind a monitor, not a disco. Raw per-frame
  levels strobe and are genuinely unpleasant to sit beside, so each channel decays toward its new
  value with separate attack and release constants — fast to brighten, slow to fall, which is how
  loudness is perceived anyway.
* **Roughly 10-20 updates/second**, and `UPDATES_PER_SEC` is a ceiling rather than a rate. Measured:
  about 12-21/s while audio is flowing and 10/s while idle (where the read timeout sets the pace).
  A chunk is 46 ms, so 21.5/s is the ceiling the audio itself imposes, and because parec delivers in
  bursts several chunks can land inside one emit window and collapse into a single frame. All of that
  is fine for a wall-wash glow — it is documented only so the number is not mistaken for a guarantee.
* **A noise floor, not a gate.** Below the floor the output fades to nothing rather than snapping
  off, so a quiet passage dims instead of blinking.
* **The clock drives the output, not the audio.** This had to be fixed after measuring it: parec
  delivers *nothing at all* while the sink is idle — not silence — so chunks arrive in bursts with
  gaps of up to two seconds (73 chunks covering 3.4s of audio across 5.4s of wall time, median
  inter-chunk gap 0 ms, maximum 2002 ms). A purely data-driven loop therefore stops emitting the
  moment the music stops, and the lights freeze on the last colour instead of fading. So reads have
  a timeout, and a timeout counts as silence.
* **Bands, not a spectral centroid.** Three bands mapped to R/G/B is recognisable — you can *see*
  that the bass is red — where a centroid-derived hue looks arbitrary and drifts oddly on speech.
* **Bands are compared by their loudest bins, not their average.** This one is not a preference, it
  is a correctness fix. The bands hold very different numbers of FFT bins — 11, 82 and 650 at the
  current settings — so averaging across a band divides a tone's energy by the band's width, and a
  pure 6 kHz tone in a 650-bin band all but vanishes. Measured on a hard-panned test tone: band
  average 0.9 versus band peak 52.5, a 58x under-reading. That is why everything came out red no
  matter what was playing. Taking the mean of the few loudest bins is width-independent.
"""
import argparse
import os
import select
import subprocess
import sys
import time

import numpy as np

RATE = 44100
CHANNELS = 2
# 2048 samples at 44.1 kHz is 46 ms, giving ~21.5 Hz resolution.
#
# Was 1024. At 43 Hz resolution the whole 20-250 Hz bass band was five bins, which is too coarse to
# tell a kick from a bass note; 2048 doubles that to eleven. The extra 23 ms of latency is invisible
# next to the smoothing constants below, which are what actually sets how fast the lights move.
CHUNK = 2048
UPDATES_PER_SEC = 25

# Band edges in Hz. Bass is deliberately narrow: most musical energy sits there, and a wide bass
# band makes everything red.
BANDS = ((20, 250), (250, 2000), (2000, 16000))

# How many of the loudest bins in a band contribute to its level.
#
# More than one so a single noisy bin cannot drive a whole colour channel; few enough that the
# figure stays a measure of the band's strongest content rather than its average, which is the bug
# this replaces. The narrowest band has 11 bins at CHUNK=2048, so 4 is a meaningful fraction of even
# that one.
TOP_BINS = 4

# Attack is faster than release, matching how loudness is perceived and avoiding a strobe on
# percussion. 0 = never move, 1 = instant.
ATTACK = 0.55
RELEASE = 0.12

# Below this RMS (of full scale) treat as silence. -60 dBFS-ish.
NOISE_FLOOR = 0.001

# How long to wait for a chunk before calling it silence.
#
# One chunk is 46 ms of audio, so this is a little over two chunks: long enough that ordinary
# burstiness in parec's delivery is not mistaken for silence, short enough that the decay starts
# promptly when playback actually stops.
READ_TIMEOUT = 0.1

# Absolute lower bound on the automatic gain. Chosen well above a typical digital noise floor so
# quiet-but-real audio still lifts the lights, while true silence cannot be amplified into white.
AGC_FLOOR = 0.02


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--device", default="@DEFAULT_MONITOR@",
                    help="parec device; the default follows whatever the output currently is")
    args = ap.parse_args()

    rec = subprocess.Popen(
        ["parec", f"--device={args.device}", "--rate=%d" % RATE,
         "--channels=%d" % CHANNELS, "--format=s16le", "--raw",
         # Without this the lights run about two seconds behind the music, which for
         # sound-reactive lighting is the difference between "reacting" and "unrelated".
         #
         # Measured, because the cause is not where anyone looks first: frames were arriving at a
         # healthy 10.5/s and CHUNK is only 46 ms, so nothing in this script was slow. The delay was
         # entirely parec's *record buffer*, which defaults to something around two seconds — it is
         # tuned for recording a file without dropouts, where latency costs nothing and an underrun
         # ruins the take. Asking for a small buffer trades that safety margin for immediacy, which
         # is the right way round here: a dropped chunk is one dark frame at 10/s and nobody sees it.
         "--latency-msec=50"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    stdin = rec.stdout
    bytes_per_chunk = CHUNK * CHANNELS * 2
    window = np.hanning(CHUNK).astype(np.float32)
    freqs = np.fft.rfftfreq(CHUNK, 1.0 / RATE)
    band_masks = [(freqs >= lo) & (freqs < hi) for lo, hi in BANDS]

    smoothed = np.zeros((CHANNELS, 3), dtype=np.float32)
    last_emit = 0.0
    min_interval = 1.0 / UPDATES_PER_SEC
    # Running peak, decaying, so quiet music still fills the range instead of sitting dim.
    agc = 1e-6

    # Own buffering, because select() must be asked about the file descriptor rather than about a
    # BufferedReader: the reader can be holding bytes that select() knows nothing about, so mixing
    # the two silently stalls.
    fd = stdin.fileno()
    buf = bytearray()
    eof = False

    while True:
        # Gather one chunk, or give up after READ_TIMEOUT and treat the gap as silence.
        deadline = time.monotonic() + READ_TIMEOUT
        while len(buf) < bytes_per_chunk and not eof:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            r, _, _ = select.select([fd], [], [], remaining)
            if not r:
                break
            part = os.read(fd, max(bytes_per_chunk - len(buf), 4096))
            if not part:
                eof = True
                break
            buf.extend(part)

        if eof and len(buf) < bytes_per_chunk:
            break

        if len(buf) >= bytes_per_chunk:
            raw = bytes(buf[:bytes_per_chunk])
            del buf[:bytes_per_chunk]
            a = np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0
            a = a.reshape(-1, CHANNELS)
            mono = a.mean(axis=1)
            rms = float(np.sqrt(np.mean(mono * mono)))
        else:
            # Nothing arrived in time. The sink is idle, so there is nothing to react to.
            a = None
            rms = 0.0

        if a is None or rms < NOISE_FLOOR:
            target = np.zeros((CHANNELS, 3), dtype=np.float32)
        else:
            # One FFT per channel, so the left and right halves of the strip can show the actual
            # stereo image rather than the same colour twice.
            raw_bands = np.empty((CHANNELS, 3), dtype=np.float32)
            for ch in range(CHANNELS):
                spec = np.abs(np.fft.rfft(a[:, ch] * window))
                for bi, m in enumerate(band_masks):
                    if not m.any():
                        raw_bands[ch, bi] = 0.0
                        continue
                    vals = spec[m]
                    k = min(TOP_BINS, vals.size)
                    # argpartition beats a full sort here and the order within the top-k is
                    # irrelevant, since they are averaged.
                    raw_bands[ch, bi] = float(np.partition(vals, -k)[-k:].mean())
            # Automatic gain, decaying: without it, quiet tracks are nearly black and loud ones
            # clip to white. Decay lets it re-adapt when the material changes.
            #
            # AGC_FLOOR is what stops it eating itself. Without an absolute minimum, the gain
            # adapts down to the *noise floor* during a silent passage, and because a noise floor is
            # roughly flat across frequency, the next chunk normalises three near-equal bands to
            # 1.0 each — full white. That is exactly what happened on the first run: the strip went
            # white on silence and then decayed, with all three channels identical.
            # One gain across BOTH channels, deliberately.
            #
            # Per-channel AGC would defeat the whole point: it normalises each side to its own peak,
            # so a track mixed hard left comes out as two equally bright halves and the stereo image
            # disappears. A shared gain keeps the relative balance, which is the thing being shown.
            agc = max(agc * 0.999, float(raw_bands.max()), AGC_FLOOR)
            target = np.clip(raw_bands / agc, 0.0, 1.0)
            # Perceptual curve. Linear amplitude looks washed out because brightness perception is
            # roughly logarithmic; a gamma of 0.6 restores the contrast the ear expects.
            target = target ** 0.6

        # Vectorised attack/release over both channels at once.
        k = np.where(target > smoothed, ATTACK, RELEASE).astype(np.float32)
        smoothed += (target - smoothed) * k

        now = time.monotonic()
        if now - last_emit >= min_interval:
            last_emit = now
            per_ch = np.clip(smoothed * 255.0, 0, 255).astype(int)
            # The overall colour stays the mean of the channels, so a consumer that only wants one
            # colour behaves exactly as before this change.
            rgb = np.clip(smoothed.mean(axis=0) * 255.0, 0, 255).astype(int)
            level = int(np.clip(smoothed.max() * 255.0, 0, 255))
            # Format: "R G B level  LR LG LB  RR RG RB". The first four fields are unchanged, so an
            # older reader keeps working and a newer one gets the split by reading further.
            print(
                f"{rgb[0]} {rgb[1]} {rgb[2]} {level} "
                f"{per_ch[0][0]} {per_ch[0][1]} {per_ch[0][2]} "
                f"{per_ch[1][0]} {per_ch[1][1]} {per_ch[1][2]}",
                flush=True,
            )

    rec.terminate()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (BrokenPipeError, KeyboardInterrupt):
        pass
