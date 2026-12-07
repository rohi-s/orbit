package dev.orbit.companion

import android.Manifest
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioManager
import android.os.Build
import android.telecom.TelecomManager
import android.util.Log

/**
 * Answering, ending and silencing this phone's calls, asked for by the laptop.
 *
 * ## Why this exists when the laptop could already do it
 *
 * It could, over ADB, by injecting `KEYCODE_HEADSETHOOK` and `KEYCODE_ENDCALL` — see
 * `daemon/src/plugin/call.rs`. That works and it has two costs. It needs **the cable**, which is most
 * of the point of a phone. And `KEYCODE_HEADSETHOOK` with nothing ringing is a media-button press,
 * which on this phone can start the assistant or *redial the last number*, so the laptop has to read
 * `dumpsys telephony.registry` over ADB before every single press just to be sure.
 *
 * Neither cost is necessary. `TelecomManager.acceptRingingCall()` and `TelecomManager.endCall()` are
 * open to an ordinary app holding the runtime permission `ANSWER_PHONE_CALLS` — no default-dialer
 * role, no signature permission, no root — and `acceptRingingCall()` with nothing ringing does
 * nothing at all. So this route needs no cable and needs no gate to keep it safe.
 *
 * ## What is genuinely out of reach
 *
 * * **`TelecomManager.silenceRinger()`** is enforced against `MODIFY_PHONE_STATE` *or* being the
 *   privileged dialer, so it is not available to Orbit at any grant the user can give. The ringer is
 *   silenced through `AudioManager` instead, which is what KDE Connect's telephony plugin does.
 * * **Anything about a VoIP call.** WhatsApp, Signal and Meet do not register self-managed
 *   connections with Telecom, so `endCall()` cannot end them. Their own notification actions can, and
 *   the laptop already forwards those — see `plugin::call::observe`, which deliberately declines to
 *   take a VoIP call over. The ringer silence *does* work for them, because it acts on the audio
 *   rather than on the call.
 * * **Knowing the caller's number.** That needs `READ_PHONE_STATE` or the default-dialer role. It is
 *   not needed: the dialer's own notification carries the resolved contact name and the laptop
 *   already receives it, so a `READ_CONTACTS` lookup here would re-derive something it already has.
 *
 * ## Why the phone puts the ringer back, and not the laptop
 *
 * Because the laptop is the end that can vanish. It sleeps, the link drops, the cable comes out —
 * and a ringer muted by a request that never gets its matching un-mute is a phone that silently
 * stops ringing for the rest of the day. So [silence] arms a restore that this phone performs from
 * its own audio-mode listener the moment the call is over ([OrbitCallAudio.onMode] calls
 * [restoreIfHeld]), and the previous ringer mode is written to `SharedPreferences` first so that
 * even this process being killed mid-call cannot lose it.
 */
object OrbitCallControl {

    private const val TAG = "OrbitCallControl"

    /** Where the pre-silence ringer mode is parked, so a process death cannot lose it. */
    private const val PREFS = "orbit_call"
    private const val KEY_HELD_MODE = "ringer_mode_before_silence"
    private const val NO_HOLD = -1

    /**
     * Permissions this feature wants, for one grant in one go.
     *
     * `ANSWER_PHONE_CALLS` is a runtime permission and genuinely optional: without it the ops below
     * refuse with `why: "permission"`, which is the laptop's signal to fall back to the key events
     * over ADB rather than to give up. Do Not Disturb access is *not* a runtime permission and is not
     * listed here — it is a special access grant, so it cannot be requested this way at all; see
     * [canSilence].
     */
    val PERMISSIONS = arrayOf(Manifest.permission.ANSWER_PHONE_CALLS)

    /** Why an op was refused, as the laptop's fallback logic reads it. See `next_after_phone`. */
    object Why {
        /** Nothing is ringing, or nothing is connected. The cable would refuse for this too. */
        const val STATE = "state"
        /** A runtime permission is missing. The cable does not need it. */
        const val PERMISSION = "permission"
        /** Do Not Disturb access is missing. The cable does not need it. */
        const val POLICY = "policy"
        /** This Android, or this phone, cannot do it by this route at all. */
        const val UNSUPPORTED = "unsupported"
    }

    /** What an op turned into: a sentence to show, and a machine-readable reason, or success. */
    data class Outcome(val ok: Boolean, val error: String? = null, val why: String? = null) {
        companion object {
            val Done = Outcome(true)
            fun no(why: String, error: String) = Outcome(false, error, why)
        }
    }

    private fun has(ctx: Context, perm: String) =
        ctx.checkSelfPermission(perm) == PackageManager.PERMISSION_GRANTED

    fun canControl(ctx: Context) = has(ctx, Manifest.permission.ANSWER_PHONE_CALLS)

    /**
     * Whether the ringer can be silenced.
     *
     * Muting `STREAM_RING` and setting the ringer mode both throw `SecurityException` without
     * notification-policy access, from API 23 onwards. Asked before acting rather than caught after,
     * because the answer is the difference between "grant this" and "something went wrong".
     */
    fun canSilence(ctx: Context): Boolean =
        ctx.getSystemService(NotificationManager::class.java)?.isNotificationPolicyAccessGranted == true

    /**
     * What an op means for a phone in [phase], with no side effects.
     *
     * Pure so the gate is testable without a phone or a call. The gate here is *not* a safety
     * measure the way the laptop's `mCallState` read is — `acceptRingingCall()` on an idle phone is
     * harmless — it is there so a refusal says something useful and so the laptop learns that the
     * call, and not the app, is what stopped it.
     */
    fun refusalFor(op: String, phase: OrbitCallAudio.Phase): Outcome? = when (op) {
        "answer" -> if (phase == OrbitCallAudio.Phase.RINGING) null else Outcome.no(
            Why.STATE,
            "the phone is ${phase.wire}, so there is no ringing call to answer",
        )

        "reject" -> if (phase == OrbitCallAudio.Phase.RINGING) null else Outcome.no(
            Why.STATE,
            "the phone is ${phase.wire}, so there is no ringing call to decline",
        )

        // Ending is allowed from either, and that is deliberate rather than lax: `endCall()` ends
        // whichever call Telecom considers foreground, and a ringing one is a call the user may
        // legitimately want gone. The laptop still separates them, because "reject" and "hang up"
        // mean different things to the person pressing the button.
        "hangup" -> if (phase == OrbitCallAudio.Phase.IDLE) Outcome.no(
            Why.STATE,
            "the phone is idle, so there is no call to end",
        ) else null

        // The ringer is only making a noise while it is ringing. Silencing an in-call phone would be
        // muting nothing, and silencing an idle one would be muting the next call somebody gets.
        "silence" -> if (phase == OrbitCallAudio.Phase.RINGING) null else Outcome.no(
            Why.STATE,
            "the phone is ${phase.wire}, so there is no ringing to silence",
        )

        else -> Outcome.no(Why.UNSUPPORTED, "no call action '$op'")
    }

    /** Answer the ringing call. */
    fun answer(ctx: Context): Outcome {
        if (!canControl(ctx)) return Outcome.no(
            Why.PERMISSION,
            "ANSWER_PHONE_CALLS is not granted, so Orbit may not answer calls on this phone",
        )
        val tm = ctx.getSystemService(TelecomManager::class.java)
            ?: return Outcome.no(Why.UNSUPPORTED, "this phone has no telecom service")
        return try {
            @Suppress("MissingPermission")
            tm.acceptRingingCall()
            Log.i(TAG, "answered the ringing call for the laptop")
            Outcome.Done
        } catch (e: SecurityException) {
            // Reported as a permission problem even though the check above passed: on some builds the
            // grant is present and the platform still refuses, and the laptop's fallback is the same
            // either way.
            Outcome.no(Why.PERMISSION, "the phone refused to answer: ${e.message}")
        } catch (e: Exception) {
            Outcome.no(Why.UNSUPPORTED, "the phone could not answer: ${e.message}")
        }
    }

    /**
     * End the current call — a ringing one is declined, a connected one hung up.
     *
     * `endCall()` arrived in API 28 and was deprecated in 29 in favour of an `InCallService`, which
     * only the default dialer may register. It is still enforced against `ANSWER_PHONE_CALLS` in
     * AOSP and is expected to work; if this Samsung build has narrowed it, the refusal comes back
     * here and the laptop falls back to `KEYCODE_ENDCALL` over the cable, which is exactly why that
     * fallback was kept rather than deleted.
     */
    fun end(ctx: Context): Outcome {
        if (Build.VERSION.SDK_INT < 28) return Outcome.no(
            Why.UNSUPPORTED,
            "ending a call from an app needs Android 9; this phone is API ${Build.VERSION.SDK_INT}",
        )
        if (!canControl(ctx)) return Outcome.no(
            Why.PERMISSION,
            "ANSWER_PHONE_CALLS is not granted, so Orbit may not end calls on this phone",
        )
        val tm = ctx.getSystemService(TelecomManager::class.java)
            ?: return Outcome.no(Why.UNSUPPORTED, "this phone has no telecom service")
        return try {
            @Suppress("MissingPermission", "DEPRECATION")
            val ended = tm.endCall()
            if (ended) {
                Log.i(TAG, "ended the call for the laptop")
                Outcome.Done
            } else {
                // A `false` is Telecom saying there was nothing it would act on. Reported as
                // unsupported rather than as a state problem so the laptop still tries the key
                // event: a VoIP call is the likely cause, and `KEYCODE_ENDCALL` sometimes reaches
                // one where Telecom does not.
                Outcome.no(
                    Why.UNSUPPORTED,
                    "Telecom would not end this call — it is most likely a VoIP call, which does " +
                        "not register with Telecom at all",
                )
            }
        } catch (e: SecurityException) {
            Outcome.no(Why.PERMISSION, "the phone refused to end the call: ${e.message}")
        } catch (e: Exception) {
            Outcome.no(Why.UNSUPPORTED, "the phone could not end the call: ${e.message}")
        }
    }

    /**
     * Stop this phone making a noise, without answering and without declining.
     *
     * Two things, because one of them is not enough. Muting `STREAM_RING` is what stops the ringtone
     * that is playing *right now*; dropping the ringer mode to silent is what stops the **vibration**,
     * which a stream mute leaves buzzing on the table. The previous mode is recorded before either,
     * so [restoreIfHeld] can undo exactly what was done.
     */
    fun silence(ctx: Context): Outcome {
        if (!canSilence(ctx)) return Outcome.no(
            Why.POLICY,
            "Orbit does not have Do Not Disturb access, which Android requires before an app may " +
                "touch the ringer. Settings › Notifications › Do Not Disturb access › Orbit",
        )
        val am = ctx.getSystemService(AudioManager::class.java)
            ?: return Outcome.no(Why.UNSUPPORTED, "this phone has no audio service")
        return try {
            // Recorded first. If the process dies between here and the next line, the restore still
            // knows where to put things back — the opposite order loses that.
            hold(ctx, am.ringerMode)
            am.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_MUTE, 0)
            am.ringerMode = AudioManager.RINGER_MODE_SILENT
            Log.i(TAG, "silenced the ringer for the laptop; will restore when the call ends")
            Outcome.Done
        } catch (e: SecurityException) {
            forget(ctx)
            Outcome.no(Why.POLICY, "the phone would not let Orbit touch the ringer: ${e.message}")
        } catch (e: Exception) {
            forget(ctx)
            Outcome.no(Why.UNSUPPORTED, "the ringer could not be silenced: ${e.message}")
        }
    }

    /**
     * Put the ringer back, if this app silenced it.
     *
     * Called when the call ends and again when the service starts, which is what covers a process
     * killed mid-call. Idempotent, and a no-op when nothing is held — so calling it on every audio
     * mode change is free.
     */
    fun restoreIfHeld(ctx: Context) {
        val held = prefs(ctx).getInt(KEY_HELD_MODE, NO_HOLD)
        if (held == NO_HOLD) return
        // Forgotten first, deliberately. A restore that throws must not be retried on every mode
        // change for the rest of the day, and the thing being restored is a user-visible setting: one
        // honest failure is better than a loop.
        forget(ctx)
        val am = ctx.getSystemService(AudioManager::class.java) ?: return
        runCatching {
            am.ringerMode = held
            am.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_UNMUTE, 0)
            Log.i(TAG, "put the ringer back to mode $held")
        }.onFailure { Log.e(TAG, "could not put the ringer back to mode $held: ${it.message}") }
    }

    /** Whether a silence of ours is currently outstanding. For the laptop's status only. */
    fun isHolding(ctx: Context) = prefs(ctx).getInt(KEY_HELD_MODE, NO_HOLD) != NO_HOLD

    private fun prefs(ctx: Context) =
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun hold(ctx: Context, mode: Int) {
        // Not overwritten if something is already held: the first value is the one from before any
        // of this touched the phone, and that is the one worth putting back.
        if (isHolding(ctx)) return
        prefs(ctx).edit().putInt(KEY_HELD_MODE, mode).apply()
    }

    private fun forget(ctx: Context) {
        prefs(ctx).edit().remove(KEY_HELD_MODE).apply()
    }
}
