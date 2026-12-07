#!/usr/bin/env python3
"""Turn an AudioSet parquet shard into 16 kHz mono WAVs, for wake-word augmentation.

The wake word has to be heard *over* whatever the room is doing — music from the laptop, a fan, someone
talking — so training mixes real background audio under the synthetic wake phrase. AudioSet is what the
upstream openWakeWord notebook uses for this.

Two things about that notebook are now wrong, and both cost an hour to find:

* its URL (`data/bal_train09.tar`) is a **404** — the dataset was repacked, and it is parquet shards now;
* `datasets` cannot decode the audio without `torchcodec`, which is a compiled dependency we do not
  need: the audio bytes sit in the parquet as a plain struct field, and `soundfile` reads them directly.

500 ten-second clips per shard, which is ~83 minutes of background — enough for augmentation, where
each clip is sampled from repeatedly at random offsets and gains.
"""

import argparse
import io
import os
import sys
import wave
from pathlib import Path

import numpy as np


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("parquet")
    ap.add_argument("out_dir")
    ap.add_argument("--limit", type=int, default=0, help="stop after this many clips (0 = all)")
    args = ap.parse_args()

    import pyarrow.parquet as pq
    import soundfile as sf

    out = Path(args.out_dir)
    out.mkdir(parents=True, exist_ok=True)
    f = pq.ParquetFile(args.parquet)
    written = 0
    for batch in f.iter_batches(batch_size=25, columns=["audio", "video_id"]):
        d = batch.to_pylist()
        for row in d:
            audio = row.get("audio") or {}
            raw = audio.get("bytes")
            if not raw:
                continue
            try:
                data, sr = sf.read(io.BytesIO(raw), dtype="int16", always_2d=True)
            except Exception as e:
                print(f"  skipped {row.get('video_id')}: {e}", file=sys.stderr)
                continue
            # Mono: mixed down rather than taking one channel, so a clip whose interesting content is
            # only on the right does not become silence.
            mono = data.mean(axis=1).astype(np.int16) if data.shape[1] > 1 else data[:, 0]
            if sr != 16000:
                n = int(len(mono) * 16000 / sr)
                mono = np.interp(
                    np.linspace(0, len(mono), n), np.arange(len(mono)), mono.astype(np.float32)
                ).astype(np.int16)
            name = (row.get("video_id") or f"clip{written:05d}").replace("/", "_")
            with wave.open(str(out / f"{name}.wav"), "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(16000)
                w.writeframes(mono.tobytes())
            written += 1
            if args.limit and written >= args.limit:
                print(f"wrote {written} background clips to {out}")
                return 0
        print(f"  {written} clips", flush=True)
    print(f"wrote {written} background clips to {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
