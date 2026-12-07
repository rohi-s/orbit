package dev.orbit.companion

import android.content.Context
import android.media.AudioManager
import android.os.Build
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Notices a call starting and ending on this phone, tells the laptop, and carries out what the laptop
 * asks of the call.
 *
 * ## This is now the laptop's primary call state, not just its duck trigger
 *
 * It always reported the audio mode and the laptop always ducked on it; what the laptop *also* did was
 * read `dumpsys telephony.registry` over ADB whenever it wanted to know the call state for any other
 * purpose — the bubble, the buttons, `orbitctl call status`. That made call state the last part of the
 * call feature that needed USB debugging switched on, and with the cable out a ringing phone was
 * invisible to the laptop while this file was reporting the ring perfectly well.
 *
 * So the laptop now believes this report first and reaches for the cable only when there is no session
 * or when what this phone last said has expired. Three consequences for this file, all of them here:
 *
 * * The raw [mode] goes on the wire beside the folded three-way `state`, because the laptop has to
 *   tell a cellular call from a VoIP one to decide whether its own Answer button would do anything.
 * * A report goes out when the raw mode moves even if the folded phase does not, because the laptop
 *   reads the arrival time of each report as the phone re-confirming the call is still live.
 * * [stop] says the call is over before it stops watching, rather than leaving the laptop's timeout
 *   to work it out ninety seconds later.
 *
 * It used to also move a running call between the earpiece, the speaker and the laptop with
 * `setCommunicationDevice`, and that was **removed at the user's request**: "the control to revert the
 * call to speaker or phone or laptop doesn't work well, we can drop it. the native phone control are
 * fine, no additionals are required." The phone's own in-call screen already does it, on every call,
 * without a notification of ours competing with it. Routing is still not this file's business; the
 * `answer`/`reject`/`hangup`/`silence` ops are about the *call*, and they live in
 * [OrbitCallControl] with the reasoning for each.
 *
 * What the laptop does with the report is duck and pause its own media — see `plugin::call` on that
 * side. This file is the trigger, and the trigger is the only part Android makes hard.
 *
 * ## Why the audio mode, and not the telephony state
 *
 * A `PHONE_STATE` broadcast needs `READ_PHONE_STATE` and only ever describes *cellular* calls, so it
 * would miss WhatsApp, Signal and every other VoIP call. The audio mode does not miss them: a cellular
 * call sets `MODE_IN_CALL`, a VoIP call sets `MODE_IN_COMMUNICATION`, a ring sets `MODE_RINGTONE`, and
 * all three are visible with no permission at all. `OnModeChangedListener` needs API 31, and below that
 * nothing is reported rather than something wrong being reported.
 *
 * ## Why three states and not a boolean
 *
 * The laptop ducks its volume on a ring and pauses its media when the call is answered, which needs
 * those two apart. The older `inCall` boolean is still sent beside the newer `state` field, because a
 * laptop running a previous build reads only that one and would otherwise stop hearing about calls
 * altogether the moment this phone is updated.
 *
 * Measured on this phone (SM-A035F, API 33) with `dumpsys audio`: an app that asks for a mode becomes
 * the mode owner and the *actual* mode follows, which is what makes [selftest] a real exercise of this
 * path rather than a simulation of it.
 */
object OrbitCallAudio {

    const val PLUGIN = "callaudio"
    private const val TAG = "OrbitCallAudio"

    /** What the phone's audio mode says is happening. */
    enum class Phase(val wire: String) { IDLE("idle"), RINGING("ringing"), IN_CALL("in-call") }

    /** The phase as last seen, for [OrbitCallControl]'s gate and for the `get` op. */
    fun phase(): Phase = phase

    private var listener: AudioManager.OnModeChangedListener? = null
    private var phase = Phase.IDLE

    /**
     * The raw audio mode behind [phase], sent alongside it purely so the laptop can say *which* kind
     * of call it is.
     *
     * The wire's three-way `state` folds `MODE_IN_CALL` (2, cellular) and `MODE_IN_COMMUNICATION`
     * (3, VoIP) into one `in-call`, because the laptop ducks and pauses identically for both. That
     * was right for the duck and lossy for everything else: the laptop now uses this report as its
     * *primary* call state and has to decide whether to offer its own Answer button, and
     * `TelecomManager.acceptRingingCall()` owns a cellular call and not a WhatsApp one. One integer
     * on a packet that already exists is cheaper than the laptop guessing from a package name.
     *
     * -1 until the mode has been read once, which is not the same as `MODE_NORMAL` (0).
     */
    private var mode = -1

    /** Start noticing calls. Safe to call more than once. */
    fun start(ctx: Context) {
        if (Build.VERSION.SDK_INT < 31) {
            Log.i(TAG, "call detection needs API 31; not running on API ${Build.VERSION.SDK_INT}")
            return
        }
        if (listener != null) return
        val am = ctx.getSystemService(AudioManager::class.java) ?: return

        val app = ctx.applicationContext
        val l = AudioManager.OnModeChangedListener { mode -> onMode(app, mode) }
        listener = l
        runCatching {
            // The main executor, not a background one: this only builds a small packet, and a listener
            // that throws because it has no Looper is worse than one that runs on the main thread.
            am.addOnModeChangedListener(ctx.mainExecutor, l)
        }.onFailure {
            Log.w(TAG, "could not watch the audio mode: ${it.message}")
            listener = null
            return
        }
        // A ringer silenced for a call that is already over, because this process was killed between
        // the silence and the restore. Undone before anything else: the phone must never come back
        // from a restart quietly ringing for nobody. A no-op when nothing is held.
        if (am.mode == AudioManager.MODE_NORMAL) {
            OrbitCallControl.restoreIfHeld(app)
        }
        // The current mode matters as much as the next change: this service is restarted often, and a
        // restart during a call would otherwise leave the laptop believing the call had ended.
        onMode(app, am.mode)
    }

    fun stop(ctx: Context) {
        val l = listener ?: return
        listener = null
        runCatching {
            ctx.getSystemService(AudioManager::class.java)?.removeOnModeChangedListener(l)
        }
        // Say so before forgetting it. The laptop's call state is now this report and nothing else
        // when there is no cable, so a service that stops mid-call while the link is still up would
        // otherwise leave the laptop ducked and paused with the one signal that could undo it
        // already switched off. It has a timeout for that, and a timeout is a worse answer than a
        // packet when a packet is available.
        val wasMidCall = phase != Phase.IDLE
        phase = Phase.IDLE
        mode = AudioManager.MODE_NORMAL
        if (wasMidCall) {
            Log.i(TAG, "call detection is stopping mid-call; telling the laptop the call is over")
            report(ctx.applicationContext)
        }
        // Back to "never read", so a later [start] reports the mode it finds rather than skipping it
        // as unchanged. That first report is what gives a freshly connected laptop something to
        // believe other than "nothing could say".
        mode = -1
    }

    private fun onMode(ctx: Context, raw: Int) {
        val next = when (raw) {
            AudioManager.MODE_RINGTONE -> Phase.RINGING
            AudioManager.MODE_IN_CALL, AudioManager.MODE_IN_COMMUNICATION -> Phase.IN_CALL
            else -> Phase.IDLE
        }
        val was = mode
        mode = raw
        // Reported when the *phase* changes, and also when the phase holds but the raw mode moves —
        // a cellular call handed to a VoIP app, or the first read after a restart. The laptop treats
        // every arriving report as the phone re-confirming that the call is still live, and its
        // stuck-state expiry reads that clock, so a report that is only ever sent on a phase change
        // means a long call is confirmed exactly once at its start.
        if (next == phase && raw == was) return
        phase = next
        Log.i(TAG, "the phone is now ${next.wire} (audio mode $raw, was $was)")
        // The call is over, so anything this app did to the ringer for it is undone here — by the
        // phone, on the phone's own signal, with no laptop in the loop. See `OrbitCallControl`.
        if (next == Phase.IDLE) {
            OrbitCallControl.restoreIfHeld(ctx)
        }
        report(ctx)
    }

    /**
     * Tell the laptop what the phone's audio is doing.
     *
     * Sent on every change and never polled: this is the laptop's only warning that a call has started,
     * and it is what turns the laptop's own volume down. `offer` rather than `send` because a call that
     * happens while the link is down is not worth queueing — by the time the link is back the state has
     * moved on, and the laptop asks with `get` when it reconnects.
     */
    private fun report(ctx: Context) {
        OrbitBus.offer(PLUGIN, buildJsonObject {
            put("op", "state")
            put("state", phase.wire)
            put("inCall", phase == Phase.IN_CALL)
            put("mode", mode)
            // Sent with every change rather than only on request, because the laptop's `call status`
            // has to be able to say *which grant is missing* the moment somebody asks why a button
            // fell back to the cable. Two booleans on a packet that already exists costs nothing,
            // and a grant revoked between calls is picked up on the next ring rather than never.
            put("canControl", OrbitCallControl.canControl(ctx))
            put("canSilence", OrbitCallControl.canSilence(ctx))
        })
    }

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (body.str("op")) {
            // Asked by the laptop whenever its own idea of the call state cannot be trusted: at
            // startup, when a session opens, and when what this phone last said has gone stale. It
            // is the reconciliation half of the laptop's stuck-state defence, so it answers with the
            // mode read *now* rather than with whatever was last pushed — the two differ exactly
            // when it matters, which is after a link drop that swallowed a change.
            "get" -> {
                runCatching {
                    ctx.getSystemService(AudioManager::class.java)?.let { onMode(ctx, it.mode) }
                }
                OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "state")
                put("state", phase.wire)
                put("inCall", phase == Phase.IN_CALL)
                put("mode", mode)
                // What the laptop may ask of this phone directly, so it can say so in `call status`
                // instead of finding out when somebody presses a button. Both are grants the user
                // gives, and both are things the laptop has a cable fallback for.
                put("canControl", OrbitCallControl.canControl(ctx))
                put("canSilence", OrbitCallControl.canSilence(ctx))
                put("ringerHeld", OrbitCallControl.isHolding(ctx))
                })
            }

            // ── acting on the call, on the phone, with no cable ────────────────────────────────
            //
            // Every one of these answers with a `result` carrying the request's `id`, because the
            // laptop waits on it: an unanswered request there means the ADB fallback fires, and a
            // silent success here would mean a call answered twice. See `plugin::call::ask_phone`.
            "answer", "reject", "hangup", "silence" -> {
                val op = body.str("op") ?: return
                val id = body.long("id")
                val out = OrbitCallControl.refusalFor(op, phase) ?: when (op) {
                    "answer" -> OrbitCallControl.answer(ctx)
                    "reject", "hangup" -> OrbitCallControl.end(ctx)
                    else -> OrbitCallControl.silence(ctx)
                }
                Log.i(TAG, "'$op' from the laptop: ok=${out.ok} why=${out.why} ${out.error ?: ""}")
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "result")
                    // Echoed even when absent so a laptop that sent none still gets a well-formed
                    // reply rather than a field it has to guess about.
                    if (id != null) put("id", id)
                    put("did", op)
                    put("ok", out.ok)
                    out.error?.let { put("error", it) }
                    out.why?.let { put("why", it) }
                })
            }

            // Hold the phone's audio mode where a call would hold it, for a few seconds, so the whole
            // chain — mode listener, packet, the laptop's duck and its restore — can be exercised
            // without phoning anybody. It is the real signal, not a stand-in: the mode change goes
            // through AudioManager and comes back through `OnModeChangedListener` like any call's.
            "selftest" -> {
                val err = selftest(ctx, body.str("phase") ?: "in-call", body.int("ms") ?: 8000)
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "result"); put("ok", err == null)
                    if (err != null) put("error", err)
                })
            }

            else -> Log.d(TAG, "ignoring op '${body.str("op")}'")
        }
    }

    /**
     * Put the phone into a call's audio mode for [ms] milliseconds and then out of it again.
     *
     * Returns null on success and a sentence on failure — the sentence is what the laptop prints.
     *
     * Capped and always handed back in a `finally`: an audio mode left at `MODE_IN_COMMUNICATION` is a
     * phone that plays its media through the earpiece until something else happens to fix it.
     */
    private suspend fun selftest(ctx: Context, which: String, ms: Int): String? {
        val am = ctx.getSystemService(AudioManager::class.java) ?: return "no audio service"
        val mode = when (which) {
            "ringing" -> AudioManager.MODE_RINGTONE
            "in-call" -> AudioManager.MODE_IN_COMMUNICATION
            else -> return "unknown phase '$which' — expected ringing or in-call"
        }
        // 30 s is longer than any test needs and short enough that a laptop crashing mid-test does not
        // leave the phone's audio in a call mode for the rest of the day.
        val hold = ms.coerceIn(500, 30_000).toLong()
        Log.w(TAG, "self-test: holding audio mode $mode for ${hold}ms")
        return try {
            am.mode = mode
            // Logged, because the request is not the same as the result: Android follows an app's
            // requested mode only while it is the mode owner, and a refused request would otherwise look
            // like the laptop's half having failed.
            Log.i(TAG, "self-test: requested $mode, actual mode is now ${am.mode}")
            kotlinx.coroutines.delay(hold)
            null
        } catch (e: Exception) {
            "the phone would not take audio mode $mode: ${e.message}"
        } finally {
            runCatching { am.mode = AudioManager.MODE_NORMAL }
                .onFailure { Log.e(TAG, "self-test: could not hand the audio mode back: ${it.message}") }
        }
    }
}
