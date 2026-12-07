package dev.orbit.companion

import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.util.Base64
import android.util.Log
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The handshake that lets the laptop start a capture of this phone's screen, and the announcement that
 * makes it impossible for that to happen quietly.
 *
 * ## The exchange
 *
 * ```text
 *   laptop --> request { want: "phone" }
 *   phone  --> challenge { nonce, salt, iterations }
 *   laptop --> answer { mac }                          HMAC(PBKDF2(passphrase, salt), nonce)
 *   phone  --> granted | denied { reason }
 * ```
 *
 * The passphrase never crosses the link, and the nonce makes a recording of the exchange worthless
 * afterwards. [OrbitScreenGuard] holds the secret; this file only moves messages and decides what to do
 * with the verdict.
 *
 * The salt and iteration count are sent deliberately. Neither is secret — their job is to make the
 * *stored* form expensive to attack offline — and the laptop cannot derive the key without them, since all
 * it has is the passphrase a person typed there.
 *
 * ## Why the phone is the one that decides
 *
 * The device being captured holds the passphrase. A secret held by the laptop would be no protection at
 * all once the laptop is compromised: it would just be a flag the attacker sets. The laptop has its own
 * guard for the laptop's screen, and the two are not interchangeable.
 *
 * ## The announcement is not optional, and it says "Orbit"
 *
 * A capture always raises a notification naming Orbit, on top of Android's own cast indicator. The
 * passphrase and the master switch only protect against someone who lacks them; the announcement is what
 * makes an *authorised* capture visible — including one authorised longer ago than the user remembers.
 *
 * Naming Orbit is the point rather than branding: a screen-capture notification that does not say Orbit
 * means something that is not Orbit is capturing.
 */
object OrbitScreenMirror {

    const val PLUGIN = "screenmirror"
    private const val TAG = "OrbitScreenMirror"
    private const val CHANNEL = "orbit-screencapture"
    private const val NOTIF_ID = 7

    /** The laptop's passphrase, for when *we* ask to see its screen. Memory only. */
    @Volatile
    private var laptopPassphrase: String? = null

    fun rememberLaptopPassphrase(p: String) {
        laptopPassphrase = p
    }

    fun forgetLaptopPassphrase() {
        laptopPassphrase = null
    }

    fun laptopPassphraseKnown(): Boolean = laptopPassphrase != null

    private fun b64(b: ByteArray): String = Base64.encodeToString(b, Base64.NO_WRAP)

    private fun unb64(s: String): ByteArray? = runCatching { Base64.decode(s, Base64.NO_WRAP) }.getOrNull()

    suspend fun onPacket(ctx: Context, body: JsonObject) {
        when (val op = body.str("op")) {
            // The laptop wants to see this phone's screen.
            "request" -> {
                if (body.str("want") != "phone") {
                    // A request for the laptop's own screen is not ours to answer.
                    return
                }
                val ch = OrbitScreenGuard.challenge(ctx)
                ch.fold(
                    onSuccess = { c ->
                        Log.i(TAG, "challenging the laptop's request to capture this screen")
                        OrbitBus.send(PLUGIN, buildJsonObject {
                            put("op", "challenge")
                            put("nonce", b64(c.nonce))
                            put("salt", b64(c.salt))
                            put("iterations", c.iterations)
                        })
                    },
                    onFailure = { e ->
                        val reason = e.message ?: "refused"
                        Log.w(TAG, "refused a capture request: $reason")
                        deny(reason)
                    },
                )
            }

            // The laptop's answer to our challenge.
            "answer" -> {
                val mac = body.str("mac")?.let { unb64(it) }
                if (mac == null) {
                    deny("unreadable answer")
                    return
                }
                val ok = OrbitScreenGuard.verify(ctx, mac)
                if (ok.isFailure) {
                    val reason = ok.exceptionOrNull()?.message ?: "wrong passphrase"
                    Log.w(TAG, "denied a capture of this screen: $reason")
                    deny(reason)
                    return
                }

                // Consent must already be held. Android requires it per MediaProjection instance and the
                // phone cannot conjure it — so a correct passphrase is necessary but not sufficient, and
                // saying which of the two is missing is the difference between a fixable message and a
                // mysterious one.
                if (!OrbitMirrorService.hasProjection) {
                    Log.w(TAG, "passphrase accepted but no screen-capture consent is held")
                    deny(
                        // The button's real label, quoted exactly. This said "Allow mirroring", which is
                        // not a button that exists anywhere in the app — so the one message whose whole
                        // job is to be actionable sent the reader looking for a control that was never
                        // there. `MainActivity` had the right name all along, two screens away.
                        "the passphrase was right, but this phone is not holding screen-capture consent. " +
                            "Open Orbit, find \"Screen mirroring\" in settings and tap \"Mirror this " +
                            "screen\" once — Android grants that to a tap and nothing else. After that " +
                            "the laptop can start it without asking again."
                    )
                    return
                }

                // Announced *before* starting. If the notification could not be posted we would rather
                // know before the capture runs than after — the announcement is the safeguard, so a
                // capture that could not announce itself should not begin.
                announce(ctx, true)

                val failure = OrbitMirrorService.startCapture()
                if (failure != null) {
                    Log.w(TAG, "capture would not start: $failure")
                    announce(ctx, false)
                    deny(failure)
                    return
                }
                Log.i(TAG, "granted a capture of this screen")
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "granted")
                    put("stream", "mirror-in")
                })
            }

            // The laptop is challenging *us*, because we asked to see its screen.
            "challenge" -> {
                val pass = laptopPassphrase
                if (pass == null) {
                    Log.w(TAG, "the laptop challenged us but its passphrase is not known here")
                    return
                }
                val nonce = body.str("nonce")?.let { unb64(it) }
                val salt = body.str("salt")?.let { unb64(it) }
                val iterations = body.int("iterations") ?: 0
                if (nonce == null || salt == null) {
                    Log.w(TAG, "the laptop sent an unreadable challenge")
                    return
                }
                // Bounded, for the same reason the laptop bounds ours: a peer that asked for a billion
                // rounds could otherwise stall this phone with nothing but a well-formed message.
                if (iterations < 1_000 || iterations > 1_000_000 || salt.size < 8 || salt.size > 64) {
                    Log.w(TAG, "the laptop's challenge parameters are out of range")
                    return
                }
                val key = OrbitScreenGuard.derive(pass, salt, iterations)
                OrbitBus.send(PLUGIN, buildJsonObject {
                    put("op", "answer")
                    put("mac", b64(OrbitScreenGuard.respond(key, nonce)))
                })
            }

            "granted" -> {
                Log.i(TAG, "the laptop granted a capture of its screen")
                // The viewer is an Activity and a background process may not start one on Android 10+, so
                // the user opens it. Told rather than silently waiting.
                toast(ctx, "Laptop approved — open \"Show the laptop's screen\"")
            }

            // The laptop's screen is locked. Mutter inhibits screencast entirely while the lock
            // shield is up, so this is not a permission that could have been granted — no passphrase
            // reaches it.
            //
            // Answered by asking the laptop to wake its greeter. That is emphatically not an unlock:
            // an earlier version of this sent an op that turned out to unlock the session outright
            // with no fingerprint, and was removed. This one presses Escape and Space on a virtual
            // keyboard, which starts the PAM conversation — so the unlock still needs your thumb.
            "locked" -> {
                Log.i(TAG, "the laptop is locked; asking it to wake the greeter")
                toast(ctx, "Laptop is locked — waking its login screen")
                OrbitBus.send(PLUGIN, buildJsonObject { put("op", "wake-greeter") })
            }

            // The login prompt is up and PAM has run, so the unlock prompt is on its way here.
            // Deliberately no automatic retry of the capture: the fingerprint is yours to give, it
            // may take a moment or never come, and a request that re-fired itself would be a capture
            // starting without anyone asking for it twice.
            "greeter-woken" -> {
                Log.i(TAG, "the laptop woke its greeter")
                toast(ctx, "Unlock it with your fingerprint, then ask for the screen again")
            }

            "denied" -> {
                val reason = body.str("reason") ?: "no reason given"
                Log.w(TAG, "the laptop refused: $reason")
                toast(ctx, "Laptop refused: $reason")
            }

            "stop" -> {
                Log.i(TAG, "the laptop stopped the capture")
                OrbitMirrorService.stopCapture()
                announce(ctx, false)
            }

            else -> Log.d(TAG, "ignoring op '$op'")
        }
    }

    /** Ask the laptop to show its screen. */
    suspend fun requestLaptopScreen(ctx: Context) {
        if (laptopPassphrase == null) {
            toast(ctx, "Enter the laptop's screen passphrase first")
            return
        }
        if (!OrbitBus.linkUp.value) {
            toast(ctx, "Laptop not connected")
            return
        }
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "request")
            put("want", "laptop")
        })
    }

    private suspend fun deny(reason: String) {
        OrbitBus.send(PLUGIN, buildJsonObject {
            put("op", "denied")
            put("reason", reason)
        })
    }

    /**
     * Raise or withdraw the "this screen is being captured" notification.
     *
     * High importance and ongoing: it is a security notice, and one that could be swiped away would be
     * worth very little. It is separate from the mirroring service's own foreground notification because
     * this one must appear for *any* capture Orbit is doing, and must be the same wording every time so
     * its absence is meaningful.
     */
    fun announce(ctx: Context, on: Boolean) {
        val nm = ctx.getSystemService(NotificationManager::class.java) ?: return
        if (!on) {
            runCatching { nm.cancel(NOTIF_ID) }
            return
        }
        runCatching {
            nm.createNotificationChannel(
                NotificationChannel(
                    CHANNEL,
                    "Screen capture in progress",
                    NotificationManager.IMPORTANCE_HIGH,
                ).apply {
                    description =
                        "Shown whenever Orbit is sending this screen to your laptop. If you see a " +
                            "screen-capture notice that does not say Orbit, something else is capturing."
                }
            )
        }
        val stop = android.app.PendingIntent.getForegroundService(
            ctx,
            NOTIF_ID,
            android.content.Intent(ctx, OrbitService::class.java)
                .setAction(OrbitService.ACTION_STOP_SCREEN_CAPTURE),
            android.app.PendingIntent.FLAG_UPDATE_CURRENT or android.app.PendingIntent.FLAG_IMMUTABLE,
        )
        val n = android.app.Notification.Builder(ctx, CHANNEL)
            .setContentTitle("Orbit is presenting your screen")
            .setContentText("Your laptop can see this screen right now.")
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setOngoing(true)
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
            .build()
        runCatching { nm.notify(NOTIF_ID, n) }
            .onFailure { Log.w(TAG, "could not announce the capture: ${it.message}") }
    }

    fun status(ctx: Context): JsonObject = buildJsonObject {
        put("guard", OrbitScreenGuard.status(ctx))
        put("projection_held", OrbitMirrorService.hasProjection)
        put("capturing", OrbitMirrorService.isCapturing)
        put("laptop_passphrase_known", laptopPassphraseKnown())
    }

    private fun toast(ctx: Context, text: String) {
        runCatching {
            android.os.Handler(android.os.Looper.getMainLooper()).post {
                android.widget.Toast.makeText(ctx, text, android.widget.Toast.LENGTH_LONG).show()
            }
        }
    }
}
