package dev.orbit.companion

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioManager
import android.media.MediaPlayer
import android.media.RingtoneManager
import android.os.Build
import android.os.CombinedVibration
import android.os.VibrationEffect
import android.os.VibratorManager
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Ring the phone so it can be found, and ask the laptop to ring so *it* can be found.
 *
 * ## Silent mode is overridden on purpose
 *
 * The sound goes out on `STREAM_ALARM`, not the notification or ring stream. A find-my-phone that
 * respects Do Not Disturb cannot find a phone that is on silent, which is the only situation where
 * anyone uses the feature.
 *
 * ## The alarm volume is restored afterwards
 *
 * Raising it is unavoidable — the phone may be at zero — but leaving it raised would mean the next real
 * alarm goes off at maximum. The previous value is captured before the change and put back when the ring
 * stops, including when it stops by timing out.
 *
 * ## It stops by itself
 *
 * A ring that only stops on command becomes permanent the moment the link drops, which is exactly when
 * you are walking away from the laptop holding the phone. [RING_MS] bounds it.
 */
object OrbitFindMe {

    const val PLUGIN = "findme"
    private const val TAG = "OrbitFindMe"

    /** How long the phone rings unattended before stopping itself. */
    private const val RING_MS = 60_000L

    /** Own scope: the self-stop timer must outlive the coroutine that started the ring. */
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /**
     * Its own channel, at high importance, so the stop button is reachable.
     *
     * Separate from the ongoing status notification: that one is deliberately quiet and low-priority,
     * and a stop button buried in a silent notification is a stop button nobody finds while the phone is
     * shrieking.
     */
    private const val CHANNEL = "orbit-ring"
    private const val NOTIF_ID = 42

    // A second channel and id, not a reuse of the pair above. The full-screen prompt and the plain Stop
    // button have to be able to exist at once: if the system declines to go full screen — which it may,
    // depending on how the permission is treated — the ordinary notification must still be sitting there.
    private const val FULLSCREEN_CHANNEL = "orbit-ring-fullscreen"
    private const val FULLSCREEN_NOTIF_ID = 46

    /**
     * Broadcast when the ring stops, so the full-screen prompt can take itself away.
     *
     * Needed because the prompt is an Activity and the ring is not: cancelling the notification does
     * nothing to an activity that has already been launched from it. Observed exactly that — the laptop
     * stopped the ring, the sound and vibration stopped, and the phone was left showing "Slide to stop"
     * for a ring that was no longer running. Sliding it then did nothing visible, which reads as the
     * gesture being broken rather than as the ring having already ended.
     */
    const val ACTION_RING_STOPPED = "dev.orbit.companion.RING_STOPPED"

    private var player: MediaPlayer? = null
    private var stopAt: Long = 0L

    /**
     * The alarm volume is remembered on **disk**, not in this object.
     *
     * This process is killed routinely — the device runs with tens of megabytes free. When that happened
     * mid-ring the singleton went with it, while the notification did not: it is `setOngoing`, so it
     * cannot be swiped away, and its Stop button reached `stop()` which returned immediately on
     * `player == null`. The result was a notification that could never be dismissed and an alarm stream
     * left at maximum for every future alarm. Persisting the level is what makes recovery possible after
     * the process that raised it is gone.
     */
    private const val PREFS = "orbit-ring"
    private const val KEY_PREV_VOLUME = "previous_alarm_volume"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            // `silent` exists so the feature can be exercised without making a noise — the sound is the
            // one part of this that cannot be tested politely. It defaults to false: a silent
            // find-my-phone is not a find-my-phone, so silence has to be asked for explicitly every time.
            "ring" -> start(ctx, silent = body.bool("silent") ?: false)
            "stop" -> stop(ctx, "the laptop asked")
            // The laptop reporting on a find-my-laptop request we made. Nothing to do but log it.
            "ringing" -> Log.i(TAG, "laptop ringing: ok=${body.bool("ok")}")
            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    private suspend fun start(ctx: Context, silent: Boolean = false) {
        if (player != null) {
            Log.i(TAG, "already ringing; extending instead of stacking a second sound")
            stopAt = System.currentTimeMillis() + RING_MS
            return
        }
        val audio = ctx.getSystemService(AudioManager::class.java)
        if (silent) {
            // Vibration and the screen still happen. Those are the parts worth testing, and they are also
            // genuinely useful on their own for a phone that is under a cushion a foot away.
            Log.i(TAG, "ringing silently: no sound, but vibration and the full-screen prompt still happen")
            vibrate(ctx)
            showStopButton(ctx)
            showFullScreen(ctx)
            stopAt = System.currentTimeMillis() + RING_MS
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "ringing"); put("ok", true); put("silent", true)
            })
            scope.launch {
                while (silentUntil() && System.currentTimeMillis() < stopAt) delay(500)
                // Guarded, exactly as the loud path guards on `player`. Without it a ring stopped by the
                // slide gesture was stopped a second time by this loop noticing it had ended — harmless in
                // effect, since stopping is idempotent, but it logged "timed out" for a ring the user had
                // just dismissed by hand and sent the laptop a second `stopped` packet saying so.
                if (silentUntil()) stop(ctx, "timed out")
            }
            return
        }
        try {
            // Captured before anything is changed, so the restore is to the real previous value rather
            // than to a guess.
            audio?.getStreamVolume(AudioManager.STREAM_ALARM)?.let { previous ->
                // Written before the change, and only if nothing is recorded yet — otherwise a second
                // ring would record the raised level as the one to restore, making it permanent.
                if (!prefs(ctx).contains(KEY_PREV_VOLUME)) {
                    prefs(ctx).edit().putInt(KEY_PREV_VOLUME, previous).commit()
                }
            }
            audio?.setStreamVolume(
                AudioManager.STREAM_ALARM,
                audio.getStreamMaxVolume(AudioManager.STREAM_ALARM),
                0,
            )
        } catch (e: Exception) {
            // Some devices refuse under DND policy. Ringing quietly is still better than not ringing.
            Log.w(TAG, "could not raise the alarm volume: ${e.message}")
        }

        val uri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_ALARM)
            ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
        try {
            player = MediaPlayer().apply {
                setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_ALARM)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build()
                )
                setDataSource(ctx, uri)
                isLooping = true
                prepare()
                // Pinned to this phone's own speaker before playing.
                //
                // Without this the ring follows the normal output route, and when the laptop is connected
                // over Bluetooth that route is the laptop — so a find-my-phone would make a noise on the
                // machine you are already sitting at and none at all on the phone you are looking for.
                // The failure is silent and total, and it happens precisely because the rest of Orbit is
                // working. `setPreferredDevice` is advisory, so a device that ignores it still rings
                // somewhere rather than not at all.
                forceToPhoneSpeaker(ctx, this)
                start()
            }
        } catch (e: Exception) {
            Log.w(TAG, "could not play the alarm: ${e.message}")
            restoreVolume(ctx)
            OrbitBus.send(PLUGIN, buildJsonObject {
                put("op", "ringing"); put("ok", false)
                put("error", "could not play a sound: ${e.message}")
            })
            return
        }

        vibrate(ctx)
        showStopButton(ctx)
        showFullScreen(ctx)
        stopAt = System.currentTimeMillis() + RING_MS
        Log.i(TAG, "ringing")
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "ringing"); put("ok", true) })

        // Self-stopping. Checked in slices so a `stop` that arrives meanwhile takes effect promptly.
        scope.launch {
            while (player != null && System.currentTimeMillis() < stopAt) {
                delay(500)
            }
            if (player != null) stop(ctx, "timed out")
        }
    }

    private suspend fun stop(ctx: Context, why: String) {
        // Everything here runs whether or not `player` is still held.
        //
        // It used to return early when `player` was null, which is exactly the state after the process is
        // killed mid-ring — leaving the un-swipeable notification up for ever and the alarm volume at
        // maximum, with the Stop button unable to do anything about either.
        val p = player
        player = null
        p?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        restoreVolume(ctx)
        // Zeroed so a silent ring's own wait loop ends too: with no MediaPlayer to go null, `stopAt` is
        // the only thing that tells it the ring is over.
        stopAt = 0
        runCatching { ctx.getSystemService(VibratorManager::class.java)?.cancel() }
        runCatching { ctx.getSystemService(NotificationManager::class.java)?.cancel(NOTIF_ID) }
        // The full-screen prompt too. It is a separate notification, so cancelling only the first one
        // leaves a "slide to stop" screen in front of a ring that has already stopped.
        hideFullScreen(ctx)
        hideFullScreen(ctx)
        // Package-scoped so this cannot be seen or spoofed by anything outside the app.
        runCatching {
            ctx.sendBroadcast(Intent(ACTION_RING_STOPPED).setPackage(ctx.packageName))
        }
        Log.i(TAG, "stopped ringing ($why)")
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "stopped"); put("why", why) })
    }

    /**
     * A notification with a Stop button, on the device that is ringing.
     *
     * This is the whole point of find-my-device from the found device's side: you have just located the
     * phone down the back of the sofa and need it to shut up, and the laptop you would otherwise use to
     * stop it may be in another room. Stopping only from the far end would make the feature
     * self-defeating.
     */
    /**
     * Send this player's audio out of the phone's own speaker, whatever else is connected.
     *
     * Separate from the player setup only because it needs the device list, and reads better named than
     * inline. Failure is logged and tolerated: a ring on the wrong speaker beats no ring.
     */
    private fun forceToPhoneSpeaker(ctx: Context, player: MediaPlayer) {
        if (Build.VERSION.SDK_INT < 28) return
        runCatching {
            val am = ctx.getSystemService(AudioManager::class.java) ?: return
            val speaker = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
                .firstOrNull { it.type == android.media.AudioDeviceInfo.TYPE_BUILTIN_SPEAKER }
            if (speaker == null) {
                Log.w(TAG, "this phone reports no built-in speaker; letting the ring route itself")
                return
            }
            if (!player.setPreferredDevice(speaker)) {
                Log.w(TAG, "the phone would not pin the ring to its speaker; it may play over Bluetooth")
            }
        }.onFailure { Log.w(TAG, "could not pin the ring to the speaker: ${it.message}") }
    }

    /**
     * Whether a ring is running at all, loud or silent.
     *
     * Read by the full-screen prompt when it starts, because a prompt can outlive its ring: the process
     * can be killed and the activity restored by the system with nothing ringing behind it.
     */
    fun isRingingNow(): Boolean = player != null || stopAt > 0

    /** True while a silent ring is still meant to be running. */
    private fun silentUntil(): Boolean = stopAt > 0

    /**
     * Put the slide-to-stop screen in front of the person holding the phone.
     *
     * Delivered as a full-screen intent on a high-importance channel rather than by starting the activity
     * directly: an app in the background may not start an activity on modern Android, and a find-my-phone
     * request always arrives while Orbit is in the background. The notification is the permitted route,
     * and it also degrades correctly — if the system decides not to go full screen, the same notification
     * is still there with its Stop button.
     */
    private fun showFullScreen(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(
                    FULLSCREEN_CHANNEL, "Ringing", NotificationManager.IMPORTANCE_HIGH
                ).apply {
                    description = "The full-screen prompt shown while this phone is being found."
                    setSound(null, null)
                    enableVibration(false)
                }
            )
        }
        // Cancelled first, so what follows is always a *new* notification.
        //
        // Android fires a full-screen intent when a notification is posted, not when it is updated — and
        // `notify()` with an id that is already present is an update. Observed exactly that: a ring whose
        // previous notification was still on screen woke the phone and showed the lock screen, with the
        // system logging that it intended to show the full-screen intent, but no prompt ever appeared. One
        // cancel makes the difference between a prompt that always appears and one that appears most of
        // the time, which for a find-my-phone is the difference between a feature and a coin flip.
        runCatching {
            ctx.getSystemService(NotificationManager::class.java)?.cancel(FULLSCREEN_NOTIF_ID)
        }

        val full = PendingIntent.getActivity(
            ctx,
            1,
            Intent(ctx, RingActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val n = android.app.Notification.Builder(ctx, FULLSCREEN_CHANNEL)
            .setContentTitle("Orbit is ringing this phone")
            .setContentText("Slide to stop.")
            .setSmallIcon(android.R.drawable.ic_lock_silent_mode_off)
            .setOngoing(true)
            .setCategory(android.app.Notification.CATEGORY_ALARM)
            .setVisibility(android.app.Notification.VISIBILITY_PUBLIC)
            .setFullScreenIntent(full, true)
            .setContentIntent(full)
            .build()
        runCatching { nm.notify(FULLSCREEN_NOTIF_ID, n) }
            .onFailure { Log.w(TAG, "could not raise the ring screen: ${it.message}") }
    }

    private fun hideFullScreen(ctx: Context) {
        runCatching {
            ctx.getSystemService(NotificationManager::class.java)?.cancel(FULLSCREEN_NOTIF_ID)
        }
    }

    private fun showStopButton(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "Find my phone", NotificationManager.IMPORTANCE_HIGH)
                    .apply {
                        description = "Shown while the phone is ringing so it can be silenced."
                        setSound(null, null)   // the alarm stream is doing the sound; not this
                        enableVibration(false) // and the vibrator is driven directly
                    }
            )
        }
        val stop = PendingIntent.getForegroundService(
            ctx,
            0,
            Intent(ctx, OrbitService::class.java).setAction(OrbitService.ACTION_STOP_RINGING),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val n = android.app.Notification.Builder(ctx, CHANNEL)
            .setContentTitle("Orbit is ringing this phone")
            .setContentText("Tap Stop to silence it.")
            .setSmallIcon(android.R.drawable.ic_lock_silent_mode_off)
            .setOngoing(true)
            .setCategory(android.app.Notification.CATEGORY_ALARM)
            // Full-screen-ish: on a locked phone the action has to be reachable without unlocking,
            // which is exactly the situation this is used in.
            .setVisibility(android.app.Notification.VISIBILITY_PUBLIC)
            .addAction(
                android.app.Notification.Action.Builder(
                    android.graphics.drawable.Icon.createWithResource(
                        ctx, android.R.drawable.ic_menu_close_clear_cancel
                    ),
                    "Stop",
                    stop,
                ).build()
            )
            .setContentIntent(stop)
            .build()
        runCatching { nm.notify(NOTIF_ID, n) }
            .onFailure { Log.w(TAG, "could not show the stop button: ${it.message}") }
    }

    /** Stop, from the phone itself. */
    suspend fun stopFromDevice(ctx: Context) = stop(ctx, "stopped on the phone")

    private fun restoreVolume(ctx: Context) {
        // Read from disk, so a ring interrupted by process death can still be undone.
        val p = prefs(ctx)
        if (!p.contains(KEY_PREV_VOLUME)) return
        val previous = p.getInt(KEY_PREV_VOLUME, -1)
        p.edit().remove(KEY_PREV_VOLUME).commit()
        if (previous < 0) return
        runCatching {
            ctx.getSystemService(AudioManager::class.java)
                ?.setStreamVolume(AudioManager.STREAM_ALARM, previous, 0)
            Log.i(TAG, "alarm volume restored to $previous")
        }.onFailure { Log.w(TAG, "could not restore the alarm volume: ${it.message}") }
    }

    /**
     * Clean up a ring left behind by a killed process.
     *
     * Called when the service starts: if a previous volume is recorded, the ring never finished, so put
     * the volume back and clear the notification before anything else happens.
     */
    fun recoverFromCrash(ctx: Context) {
        if (!prefs(ctx).contains(KEY_PREV_VOLUME)) return
        Log.w(TAG, "a ring was interrupted by the process dying; undoing it")
        restoreVolume(ctx)
        runCatching { ctx.getSystemService(NotificationManager::class.java)?.cancel(NOTIF_ID) }
        // The full-screen prompt too. It is a separate notification, so cancelling only the first one
        // leaves a "slide to stop" screen in front of a ring that has already stopped.
        hideFullScreen(ctx)
    }

    private fun vibrate(ctx: Context) {
        runCatching {
            val vm = ctx.getSystemService(VibratorManager::class.java) ?: return
            val pattern = longArrayOf(0, 400, 300, 400, 300)
            vm.vibrate(
                CombinedVibration.createParallel(
                    VibrationEffect.createWaveform(pattern, 0)
                )
            )
        }.onFailure { Log.d(TAG, "no vibration: ${it.message}") }
    }

    /** Ask the laptop to ring, for finding it. */
    suspend fun ringLaptop() {
        OrbitBus.send(PLUGIN, buildJsonObject { put("op", "ring") })
    }
}
