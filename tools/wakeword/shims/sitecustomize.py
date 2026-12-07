"""Applied to every Python process that has this directory on PYTHONPATH.

`openwakeword.data` imports `acoustics` for one thing — its coloured-noise generator — and
`acoustics.__init__` eagerly pulls in a spherical-harmonics module that calls `scipy.special.sph_harm`,
removed in SciPy 1.15. Nothing in the training path touches spherical harmonics, so restoring the name
in terms of its replacement is the whole fix.

This lives in a `sitecustomize.py` on a directory of its own, rather than being patched into the
training script, because the training stages run as *subprocesses* of `openwakeword.train` — a shim
applied in the parent process would not reach them, which is exactly the mistake this file replaced.
"""

try:
    import scipy.special as _sp

    if not hasattr(_sp, "sph_harm") and hasattr(_sp, "sph_harm_y"):
        # Renamed in SciPy 1.15, with its first two and last two arguments swapped:
        # old sph_harm(m, n, theta, phi) == new sph_harm_y(n, m, phi, theta).
        _sp.sph_harm = lambda m, n, theta, phi: _sp.sph_harm_y(n, m, phi, theta)
except Exception:
    # A shim must never be the reason a process cannot start.
    pass


# ── torchaudio.info, removed in torchaudio 2.9 ──────────────────────────────────────────────────────
#
# `openwakeword.data` calls `torchaudio.info(path)` to get clip durations before deciding how to sample
# background audio from them. The function was deleted when torchaudio moved to torchcodec, so the
# augmentation stage dies on a library change unrelated to anything it does.
#
# Only three fields are ever read — `num_frames`, `sample_rate`, `num_channels` — and `soundfile`
# reports all three from the file header without decoding the audio, which is what the original did
# too. Restoring the name is cheaper and less fragile than patching three call sites in a vendored
# copy of a 1000-line module we otherwise run unmodified.
def _install_torchaudio_info():
    try:
        import torchaudio

        if hasattr(torchaudio, "info"):
            return
        import soundfile as sf

        class _Info:
            """The subset of torchaudio's AudioMetaData that openWakeWord actually reads."""

            __slots__ = ("num_frames", "sample_rate", "num_channels", "bits_per_sample", "encoding")

            def __init__(self, path):
                i = sf.info(str(path))
                self.num_frames = i.frames
                self.sample_rate = i.samplerate
                self.num_channels = i.channels
                self.bits_per_sample = 16
                self.encoding = i.subtype

        # RuntimeError, deliberately: two of the three call sites catch exactly that around this call,
        # and an unreadable file is meant to be skipped rather than to end a run of 24,000 clips.
        def info(path, *_a, **_kw):
            try:
                return _Info(path)
            except Exception as e:
                raise RuntimeError(str(e)) from e

        torchaudio.info = info
    except Exception:
        pass


_install_torchaudio_info()


# ── multiprocessing start method, changed in Python 3.14 ────────────────────────────────────────────
#
# Python 3.14 changed the default start method on Linux from `fork` to `forkserver`. Under `fork` a
# child inherits the parent's memory, so a closure or lambda passed to a worker needs no pickling;
# under `forkserver` everything crossing the boundary must be picklable, and openWakeWord's training
# DataLoader passes a lambda. The failure is `_pickle.PicklingError: Can't pickle <function <lambda>>`
# raised from `torch/utils/data/dataloader.py`, which says nothing about start methods and sends you
# looking at torch.
#
# Forced back to `fork` for these processes only — the code was written against fork semantics, and
# this shim is on the path of nothing else.
try:
    import multiprocessing as _mp

    if _mp.get_start_method(allow_none=True) != "fork":
        _mp.set_start_method("fork", force=True)
except Exception:
    pass


# ── Worker count, which is a memory decision here and not a speed one ───────────────────────────────
#
# `openwakeword/train.py` builds its DataLoader with `num_workers=n_cpus, prefetch_factor=16`. On this
# machine that is 8 workers each holding 16 prefetched batches — 128 batches in flight, every one of
# them also holding an mmap of the 17 GB negative-features file. Combined with a 2 GB model locked into
# RAM by the daemon, that was enough to exhaust a 15 GB machine and have the kernel kill the user's
# editor.
#
# Reporting 4 CPUs halves the workers. It costs nothing in throughput: measured on the Whisper sidecar,
# asking this 4-core/8-thread 15 W part for all 8 threads made decoding **50% slower**, because two
# threads on one core contend for the same execution units. So the honest figure is also the fast one.
#
# Done here rather than by editing the openWakeWord clone, which is a reference checkout meant to be
# read as upstream wrote it.
try:
    import os as _os

    _real_cpu_count = _os.cpu_count

    def _physical_cpu_count():
        try:
            seen = set()
            for cpu in _os.listdir("/sys/devices/system/cpu"):
                if not cpu.startswith("cpu") or not cpu[3:].isdigit():
                    continue
                with open(f"/sys/devices/system/cpu/{cpu}/topology/thread_siblings_list") as f:
                    seen.add(f.read().strip())
            if seen:
                return len(seen)
        except OSError:
            pass
        n = _real_cpu_count() or 4
        return max(1, n // 2)

    _os.cpu_count = _physical_cpu_count
except Exception:
    pass


# ── DataLoader prefetch depth, which is where the memory actually goes ──────────────────────────────
#
# `openwakeword/train.py` asks for `prefetch_factor=16`. With 4 workers that is 64 batches held in
# flight, each of ~1124 feature windows — hundreds of MB of anonymous memory that cannot be reclaimed,
# on top of every worker's mmap of the 17 GB negatives file.
#
# Measured consequence of not clamping it: under a 3.2 GB `MemoryHigh` the job sat at **11.7% CPU for
# 84 minutes**, because `MemoryCurrent` stabilised *above* the limit and the kernel spent the time
# reclaiming pages instead of letting the process compute. A memory cap does not make a job smaller; it
# makes an oversized job thrash. The job has to be made smaller.
#
# 2 is ample here: batches are produced from a memory-mapped array, so a worker refills its queue in
# microseconds and deep prefetching buys nothing.
try:
    import torch.utils.data as _tud

    _real_init = _tud.DataLoader.__init__

    def _capped_init(self, *a, **kw):
        if kw.get("prefetch_factor") is not None and kw.get("num_workers", 0):
            kw["prefetch_factor"] = min(kw["prefetch_factor"], 2)
        return _real_init(self, *a, **kw)

    _tud.DataLoader.__init__ = _capped_init
except Exception:
    pass
