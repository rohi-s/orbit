package dev.orbit.companion

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The phone as a speaker for the laptop: plays the laptop's own output, arriving as raw PCM on the
 * bulk plane's `audio-out` stream.
 *
 * The mirror image of `audio-in`, which sends *this* phone's playback to the laptop. Both exist
 * because the useful direction depends on where the good speaker is, and here the laptop's speakers
 * are the bad ones.
 *
 * ## Why an object with its own thread rather than a Service
 *
 * Ordinary audio playback needs no foreground-service type and no runtime permission — unlike
 * capture, which is why `OrbitMirrorService` exists for the other direction. [OrbitService] is
 * already a foreground service holding the process up, so a coroutine here outlives an Activity and
 * survives the screen going off without adding a second service, a second notification, or a line
 * of manifest.
 *
 * ## Latency, which is the whole feature
 *
 * Nothing is decoded: the wire is 48 kHz 16-bit stereo PCM, so a frame goes from the socket into
 * `AudioTrack` unmodified. What is left to get wrong is buffering, and there are two rules:
 *
 * * **Write non-blocking and drop what does not fit.** A blocking write would push back on the
 *   socket, the socket would fill, and the delay between the laptop making a sound and the phone
 *   playing it would grow to however much TCP had decided to hold — unbounded, invisible, and
 *   permanent until the stream restarted. Dropping caps it instead: the queue can never exceed the
 *   track's own buffer.
 * * **Shed the queue back to [TARGET_MS] whenever it grows past it.** The two clocks are not the
 *   same clock. The laptop's 48 kHz and this phone's 48 kHz differ by tens of parts per million, so
 *   one of them wins by ~35 ms per hour, every hour, and a stream left alone drifts into exactly the
 *   lag this feature exists to avoid. Dropping one 20 ms frame when the queue is too deep costs a
 *   click that nobody will hear and holds the delay where it started.
 *
 * ## Teardown
 *
 * Three independent ways this stops, because the phone must not be left playing into a link that is
 * gone: the socket ends (the laptop's `stop-stream`, or its process dying), the laptop asks it to
 * (`op: stop`), or [WATCHDOG_MS] passes with nothing arriving at all. The last one is what covers a
 * laptop that vanished without a FIN — the daemon sends a keep-alive every 3 s even while suppressing
 * silence, so a 12-second silence really does mean the other end is gone. A blocking socket read
 * cannot time itself out, so the watchdog closes the socket under it.
 */
object OrbitDeskAudio {

    const val PLUGIN = "deskaudio"
    private const val TAG = "OrbitDeskAudio"

    /** One wire frame at 48 kHz stereo. Matches the daemon's 20 ms `parec` period. */
    private const val PERIOD_MS = 20

    /**
     * How much audio may sit queued in the track before a frame is dropped to shed it.
     *
     * This is the knob that sets the delay, and both halves of it were measured on this device
     * rather than reasoned about:
     *
     * * The queue really does sit exactly here. At 60 ms, `AudioTimestamp` reported 81.5-86.0 ms of
     *   presentation delay across a 30 s run, with the queue pinned at 4160 frames and only 4 frames
     *   dropped — so the drop rule below is what holds it, and lowering this lowers the delay
     *   one-for-one.
     * * **The device path adds 1280 frames — 27 ms — on top.** That is the gap between
     *   `playbackHeadPosition`, which this rule uses because it is free to read, and the
     *   `framePosition` in an `AudioTimestamp`, which is what has actually reached the output. So
     *   30 ms here is about 57 ms of real delay, not 30.
     *
     * ## 30 ms was below the floor, and it shredded the audio
     *
     * Measured 2026-08-26 against a 25 s continuous tone: **765 frames played, 587 dropped — 43%.**
     * The delay figure looked perfect the whole time (32-37 ms, exactly on target), which is what hid
     * it: the rule was hitting its latency goal by throwing away nearly half the sound.
     *
     * The arithmetic is in the bullet above and was written down before the bug existed. `queued` is
     * `written - playbackHeadPosition`, and **1280 frames of that is device path, not queue.** At
     * `TARGET_MS = 30` the allowance is 1440 frames, so the real slack is 1440 - 1280 = **160 frames**
     * — a sixth of one 20 ms packet. Every packet that arrived while the previous one was still in
     * flight was over the line and dropped.
     *
     * So "lowering this lowers the delay one-for-one" is true only down to a floor, and 30 was under
     * it. The floor is now computed rather than trusted to a comment — see [minQueueFrames] — so this
     * knob can be turned for Wi-Fi jitter without being able to shred audio again.
     *
     * 60 ms is the value the measurements in the bullets above were actually taken at: a 30 s run with
     * the queue pinned at 4160 frames and **4** frames dropped. Restored.
     */
    private const val TARGET_MS = 60

    /**
     * Frames between `playbackHeadPosition` and what has really reached the speaker on this device.
     *
     * Measured, not guessed: it is the gap between the head position — which the drop rule uses
     * because it is free to read — and the `framePosition` in an `AudioTimestamp`, which is what has
     * actually been presented. 1280 frames is 27 ms at 48 kHz.
     *
     * It matters here because it is counted *inside* `queued` while not being queue at all, so any
     * threshold below it is a threshold below zero real buffering.
     */
    private const val DEVICE_PATH_FRAMES = 1280

    /**
     * Nothing at all for this long means the laptop is gone. Its keep-alive is every 3 s.
     *
     * Six missed keep-alives rather than three, which is a number that was measured rather than
     * chosen. At 12 s this fired once on a link that had not failed — a run over USB tethering
     * (0.73 ms RTT, 0% loss measured) went 12 s with nothing arriving while another stream was being
     * started on the same phone, and tore down a stream that would have recovered. A false teardown
     * costs the user an `orbitctl audio-out on`; being slow to notice a dead laptop costs a held
     * `AudioTrack` for a few more seconds, which nobody can hear.
     */
    private const val WATCHDOG_MS = 20_000L

    /** How often the delay figures go to the log. See [logLatency]. */
    private const val REPORT_MS = 10_000L

    private val scope = CoroutineScope(Dispatchers.IO + SupervisorJob())

    @Volatile private var job: Job? = null
    @Volatile private var bulk: OrbitBulk? = null
    @Volatile private var track: AudioTrack? = null
    @Volatile private var focus: AudioFocusRequest? = null
    @Volatile private var lastRxMs = 0L

    /** Counters, so a complaint about the sound can be answered with numbers. */
    @Volatile private var framesPlayed = 0L
    @Volatile private var framesDropped = 0L
    @Volatile private var keepAlives = 0L

    val isPlaying: Boolean get() = job?.isActive == true

    /**
     * Playing state as something the UI can watch, rather than a value it has to poll.
     *
     * `isPlaying` reads a job handle, which is correct and useless to Compose — nothing recomposes
     * when a coroutine ends. Kept in step inside [start] and [stop] rather than derived, because the
     * stream can also end on its own (the laptop stops, audio focus is lost, the link drops) and the
     * button has to come back up on its own when it does.
     */
    private val _routed = kotlinx.coroutines.flow.MutableStateFlow(false)
    val routed: kotlinx.coroutines.flow.StateFlow<Boolean> = _routed

    /**
     * Ask the laptop to send its sound here.
     *
     * The laptop initiates the *stream* — it owns the sound and the phone dials the bulk plane back —
     * but until now it also had to initiate the *decision*, which left the only ways in
     * (`AudioOutStart`, `orbitctl audio-out on`) on the laptop. That is the wrong side for a feature
     * whose whole point is that you are not at the laptop. `request` is the missing direction.
     */
    fun request(): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "request") })

    /** Give it back to the laptop's own speakers. */
    fun release(): Boolean =
        OrbitBus.offer(PLUGIN, buildJsonObject { put("op", "release") })

    fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            "start" -> {
                val rate = body.int("sample_rate") ?: 48_000
                val channels = body.int("channels") ?: 2
                start(ctx, rate, channels)
            }
            "stop" -> stop("the laptop stopped it")
            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    /**
     * Open the stream and start playing. Idempotent: a second start while playing is ignored rather
     * than opening a second socket, because two `AudioTrack`s on the same stream is not "louder",
     * it is two copies of the audio a few tens of milliseconds apart.
     */
    fun start(ctx: Context, rate: Int, channels: Int) {
        synchronized(this) {
            if (isPlaying) {
                Log.i(TAG, "already playing; ignoring a duplicate start")
                scope.launch { report("playing") }
                return
            }
            job = scope.launch { play(ctx, rate, channels) }
            _routed.value = true
        }
    }

    fun stop(reason: String) {
        synchronized(this) {
            val j = job ?: return
            Log.i(TAG, "stopping: $reason")
            job = null
            // The socket is closed here rather than left to the coroutine, because the coroutine is
            // almost certainly parked in a blocking `readFrame` and cancelling a coroutine does not
            // interrupt a blocking read — there is no suspension point inside one. Closing the socket
            // is what makes that read throw.
            runCatching { bulk?.close() }
            j.cancel()
            _routed.value = false
            scope.launch { report("stopped", reason) }
        }
    }

    private suspend fun play(ctx: Context, rate: Int, channels: Int) {
        val client = OrbitClient(ctx)
        // The remembered address first, exactly as `OrbitMirrorService` does and for the same
        // measured reason: the laptop announces periodically, so waiting for a broadcast spends most
        // of an interval doing nothing, and spends the whole timeout if broadcast is filtered.
        val found = client.lastKnownPeer() ?: client.awaitAnnouncement(timeoutMs = 15_000)
        if (found == null) {
            Log.w(TAG, "no laptop found by memory or announcement")
            report("failed", "the phone could not find the laptop's address")
            return
        }
        val (peer, addr) = found

        val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val bytesPerAudioFrame = channels * 2
        val periodBytes = rate * bytesPerAudioFrame * PERIOD_MS / 1000
        val minBuf = AudioTrack.getMinBufferSize(rate, chMask, AudioFormat.ENCODING_PCM_16BIT)
        if (minBuf <= 0) {
            report("failed", "this phone will not open a ${rate} Hz x$channels output")
            return
        }
        // ── Room for the worst jitter this link has been measured at ──────────────
        //
        // Five periods — 100 ms — could not work here, and the reason was already written down in this
        // file: jitter on this home network was measured at **up to 260 ms**. A buffer of 100 ms cannot
        // absorb a 260 ms late burst, so the track starves; measured 2026-08-26, 165 underruns in 20 s
        // of continuous audio.
        //
        // The room is still headroom rather than the operating point — the drop rule below keeps
        // *occupancy* low — so a deeper buffer costs nothing when the link is well behaved. It only
        // means the rule has somewhere to go when the link is not.
        val bufBytes = maxOf(minBuf, periodBytes * 15)

        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val am = ctx.getSystemService(AudioManager::class.java)

        val t = runCatching {
            AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(rate)
                        .setChannelMask(chMask)
                        .build()
                )
                .setBufferSizeInBytes(bufBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                // Deliberately NOT PERFORMANCE_MODE_LOW_LATENCY, which this asked for until
                // 2026-08-26. That flag puts the track on the fast mixer path, and the fast path comes
                // with a small fixed buffer — the log showed the 4800-frame minimum being handed back
                // however much was requested. It is the right ask for a game synthesising its own
                // audio and the wrong one for playing another machine's sound across a Wi-Fi link with
                // 260 ms of jitter, where the buffer is the entire defence. Robustness beats a shorter
                // mixer period here, and the adaptive target below is what keeps the delay honest.
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_NONE)
                .build()
        }.getOrElse {
            Log.w(TAG, "could not open an AudioTrack: ${it.message}")
            report("failed", "this phone would not open an audio output: ${it.message}")
            return
        }

        val link = OrbitBulk.open(
            client, peer, addr, "audio-out",
            width = 0, height = 0, fps = 0,
            sampleRate = rate, channels = channels,
        )
        if (link == null) {
            t.release()
            // The laptop's refusal reason is already logged by OrbitBulk; the common one is the
            // other audio direction holding the slot, which is a feedback loop and deliberate.
            report("failed", "the laptop refused the audio-out stream — see its journal; the usual " +
                "cause is audio-in already running, which cannot share with this")
            return
        }

        // Focus is requested *after* the stream is open, so a refusal does not silence the phone's
        // own music for nothing. GAIN rather than a transient duck: this is now the phone's audio
        // output, and having the laptop's sound mixed under a track the phone is also playing is
        // never what anyone meant.
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attrs)
            .setOnAudioFocusChangeListener { change ->
                // Anything that takes focus outright — a call, an alarm — ends this rather than
                // ducking it. A laptop that is still being listened to through a phone that is
                // ringing is not a state worth engineering for.
                if (change == AudioManager.AUDIOFOCUS_LOSS) stop("another app took audio focus")
            }
            .build()
        focus = req
        val granted = runCatching { am?.requestAudioFocus(req) }.getOrNull()
        if (granted != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
            // Not fatal: play anyway. Focus is politeness between apps, and refusing to make any
            // sound because the system would not grant it turns a mixed-audio annoyance into a
            // feature that silently does nothing.
            Log.w(TAG, "audio focus not granted ($granted); playing anyway")
        }

        bulk = link
        track = t
        framesPlayed = 0
        framesDropped = 0
        keepAlives = 0
        lastRxMs = System.currentTimeMillis()
        t.play()
        report("playing")
        Log.i(TAG, "playing ${peer.deviceName}'s audio at $rate Hz x$channels, " +
            "buffer ${bufBytes / bytesPerAudioFrame} frames, target ${TARGET_MS}ms")

        val watchdog = scope.launch { watch() }
        var nextReport = System.currentTimeMillis() + REPORT_MS
        // Frames of audio written but not yet played. `Int` on purpose: both counters wrap at 2^31
        // and the difference stays right across the wrap, which a `Long` cast of one of them would
        // quietly stop doing.
        var written = 0
        // The knob, and the floor it cannot go under. See [TARGET_MS] and [DEVICE_PATH_FRAMES]: a
        // threshold below one device path plus one wire packet is a threshold that drops sound to hit
        // a latency number, which is exactly what it did.
        val periodFrames = rate * PERIOD_MS / 1000
        val minQueueFrames = DEVICE_PATH_FRAMES + periodFrames

        // ── The start threshold, or the track never starts at all ─────────────────
        //
        // A deep-buffer AudioTrack does not begin playing when `play()` is called. It begins when the
        // buffer holds its *start threshold*, and the default threshold is **the whole buffer**. That
        // is fine for a player that writes a file as fast as it can and disastrous here, because this
        // deliberately caps occupancy far below the buffer: the rule refuses to feed the track enough
        // to ever start, `playbackHeadPosition` stays 0, `queued` therefore only grows, and every
        // packet is dropped for ever.
        //
        // Measured exactly that way on 2026-08-26 after the buffer was deepened to 15 periods:
        // `queued=3840 target=2880 written=3840 head=0 state=3` — PLAYING, fed, and permanently
        // silent. The old 5-period buffer hid it because its threshold was small enough to clear.
        //
        // So the threshold is set to the same floor the drop rule uses. The buffer stays deep, because
        // depth is headroom for jitter; the threshold decides when playback *starts*, and those are
        // different questions that share one default.
        runCatching {
            t.startThresholdInFrames = minQueueFrames
        }.onFailure {
            Log.w(TAG, "could not set a start threshold (${it.message}); if audio never begins, " +
                "this is why — the default threshold is the whole buffer")
        }
        // ── The target adapts upward, and only upward ─────────────────────────────
        //
        // A fixed number cannot be right for both links this runs over. Over USB tethering the
        // measured jitter is 0.13 ms and 60 ms of queue is generous; over this home Wi-Fi it is up to
        // 260 ms and 60 ms starves the track. Rather than pick one and be wrong half the time, start
        // low and let the link raise it: every underrun means the queue was too shallow *for this
        // link*, which is the only evidence that matters.
        //
        // Upward only, within a session. Lowering it again on a quiet spell would re-starve the track
        // the next time the link hiccuped, and oscillating latency is more noticeable than latency.
        val ceilingFrames = maxOf(minQueueFrames, bufBytes / bytesPerAudioFrame - periodFrames)
        var targetFrames = maxOf(rate * TARGET_MS / 1000, minQueueFrames)
        var lastUnderruns = 0
        Log.i(TAG, "queue target ${targetFrames * 1000 / rate}ms, floor " +
            "${minQueueFrames * 1000 / rate}ms, ceiling ${ceilingFrames * 1000 / rate}ms")
        try {
            while (true) {
                val frame = link.readFrame() ?: break
                lastRxMs = System.currentTimeMillis()
                if (frame.isEmpty()) {
                    // The keep-alive. Proof the laptop is there and simply not making a sound —
                    // which, because the daemon drops digital silence, is what quiet looks like on
                    // this stream rather than a stream of zeros.
                    keepAlives++
                    continue
                }
                // Starving means the queue was too shallow for this link. Grow it by a whole period
                // — a smaller step would need several underruns to make a difference, and each of
                // those is audible.
                val underruns = runCatching { t.underrunCount }.getOrDefault(lastUnderruns)
                if (underruns > lastUnderruns && targetFrames < ceilingFrames) {
                    lastUnderruns = underruns
                    targetFrames = minOf(ceilingFrames, targetFrames + periodFrames)
                    Log.i(TAG, "underrun; queue target now ${targetFrames * 1000 / rate}ms")
                } else if (underruns > lastUnderruns) {
                    lastUnderruns = underruns
                }

                val head = t.playbackHeadPosition
                val queued = written - head
                // Never starve the start. If nothing has played yet the track is still below its
                // threshold, and holding audio back to protect a latency target we are not yet meeting
                // is how the deadlock above happened. Belt and braces on top of the threshold set
                // above: if some device refuses that call, over-buffering by a few packets is a cost
                // nobody can hear, and silence is not.
                if (head == 0 && queued <= ceilingFrames) {
                    // fall through to the write
                } else if (queued > targetFrames) {
                    framesDropped++
                    // Rate-limited, because a stuck queue drops every packet and would otherwise
                    // write fifty lines a second. Logged at all because the *reports* live on the
                    // write path below, so a permanently-full queue is completely silent otherwise —
                    // which is exactly how this went undiagnosed once.
                    if (framesDropped % 50L == 1L) {
                        Log.w(TAG, "dropping: queued=$queued target=$targetFrames written=$written " +
                            "head=$head state=${t.playState} dropped=$framesDropped")
                    }
                    continue
                }
                val n = t.write(frame, 0, frame.size, AudioTrack.WRITE_NON_BLOCKING)
                if (n < 0) {
                    Log.w(TAG, "AudioTrack.write failed with $n")
                    break
                }
                written += n / bytesPerAudioFrame
                framesPlayed++
                if (n < frame.size) framesDropped++
                if (System.currentTimeMillis() >= nextReport) {
                    nextReport = System.currentTimeMillis() + REPORT_MS
                    logLatency(t, written, rate)
                }
            }
        } catch (e: Throwable) {
            Log.w(TAG, "playback ended: ${e.message}")
        } finally {
            watchdog.cancel()
            runCatching { am?.abandonAudioFocusRequest(req) }
            focus = null
            runCatching { t.pause(); t.flush(); t.release() }
            track = null
            runCatching { link.close() }
            bulk = null
            Log.i(TAG, "playback stopped: $framesPlayed frames played, $framesDropped dropped, " +
                "$keepAlives keep-alives")
            // Only if this coroutine is still the current one. A `stop()` that ran concurrently has
            // already reported, and a second report would say "stopped" after the next "playing".
            if (job?.isActive != true) {
                job = null
                report("stopped", "the stream ended")
            }
        }
    }

    /**
     * Say how far behind the phone actually is, in milliseconds, measured rather than assumed.
     *
     * `AudioTimestamp` is the only honest source for this: it reports a frame position that has been
     * **presented at the output** together with the clock time it was presented, so it includes the
     * mixer and the device path that nothing in this process can see. Everything else on offer —
     * bytes written, the buffer size that was asked for — describes what this code did, not what
     * came out of the speaker.
     *
     * `written - framePosition` is what is still queued, and subtracting the age of the timestamp
     * gives the delay a frame written right now will experience. Add the capture end's 20 ms
     * (`node.latency = 960/48000`, confirmed on the laptop's own graph) and the link, and that is
     * the whole of it.
     */
    private fun logLatency(t: AudioTrack, written: Int, rate: Int) {
        val ts = android.media.AudioTimestamp()
        if (!runCatching { t.getTimestamp(ts) }.getOrDefault(false)) {
            // Not every device populates it, and it is empty until enough has been played. Worth a
            // line even so: the absence of a latency figure is itself the answer to "why is there no
            // latency figure".
            Log.i(TAG, "no AudioTimestamp yet; queued ${written - t.playbackHeadPosition} frames, " +
                "$framesDropped dropped")
            return
        }
        val queued = written.toLong() - ts.framePosition
        val sinceTs = (System.nanoTime() - ts.nanoTime) / 1_000_000.0
        val aheadMs = queued * 1000.0 / rate - sinceTs
        // Underruns are the cost side of TARGET_MS and the only honest way to judge it: a queue too
        // shallow for the link's jitter shows up here and nowhere else, since a gap in the audio
        // sounds exactly like a gap in the music.
        val underruns = runCatching { t.underrunCount }.getOrDefault(-1)
        Log.i(TAG, "phone-side delay %.1f ms (%d frames queued), dropped %d, underruns %d, keep-alives %d"
            .format(aheadMs, queued, framesDropped, underruns, keepAlives))
        // Sent as well as logged. The laptop cannot otherwise tell a working stream from one whose
        // bytes leave the socket and go nowhere — its own counters describe only its own end.
        // `offer`, not `send`: the next report supersedes this one, so dropping it under
        // backpressure is correct and blocking the playback loop for it would not be.
        OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "progress")
            put("frames_played", framesPlayed)
            put("frames_dropped", framesDropped)
            put("delay_ms", aheadMs)
            put("underruns", underruns)
        })
    }

    /**
     * Close the socket if nothing has arrived for [WATCHDOG_MS].
     *
     * This is the case a socket cannot report: the laptop's process is killed and no FIN or RST ever
     * arrives, so the read below simply never returns and the phone holds an `AudioTrack`, audio
     * focus and a socket open indefinitely. The daemon's own keep-alive is what makes a silence this
     * long unambiguous.
     */
    private suspend fun watch() {
        while (true) {
            delay(2_000)
            if (System.currentTimeMillis() - lastRxMs > WATCHDOG_MS) {
                stop("nothing arrived for ${WATCHDOG_MS / 1000}s; the laptop is gone")
                return
            }
        }
    }

    private suspend fun report(op: String, reason: String? = null) {
        runCatching {
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", op)
                if (reason != null) put("reason", reason)
                put("frames_played", framesPlayed)
                put("frames_dropped", framesDropped)
            })
        }.onFailure { Log.d(TAG, "could not report '$op': ${it.message}") }
    }

    fun status(): JsonObject = buildJsonObject {
        put("playing", isPlaying)
        put("frames_played", framesPlayed)
        put("frames_dropped", framesDropped)
        put("keep_alives", keepAlives)
    }
}
