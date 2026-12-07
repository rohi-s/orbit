package dev.orbit.companion

import android.content.Intent
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.orbit.companion.ui.OrbitApp
import dev.orbit.companion.ui.OrbitTheme

/**
 * The app's one window: Orbit's theme, and the five-tab shell inside it.
 *
 * This used to *be* the interface — a single scrolling diagnostic page, written when there was no
 * design system to build against. That page became the More tab, and on 2026-09-25 was rebuilt as real
 * settings (`ui/Settings.kt`) with the diagnostics folded under "About this phone". The rule it was
 * written against still holds there: a grant that cannot be given from code prints its literal Settings
 * path, and the fingerprint is shown plainly enough to compare against `orbitctl identity`.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        // Full screen, with the bars a swipe away.
        //
        // `BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE` is the whole feature: the status and navigation bars are
        // hidden, a swipe from the edge brings them back over the content for a few seconds, and they leave
        // again on their own. The alternative behaviours are worse for this app — the default makes a swipe
        // *resize* the layout, which on the trackpad screen would move the pad out from under a finger
        // mid-gesture.
        //
        // Why the whole app rather than only the trackpad and the mirror: those two want every pixel, but
        // an app that is full screen on two screens and not on the other three announces itself every time
        // you change tab, and the pager makes that a swipe away. One behaviour throughout is calmer.
        //
        // ── The camera band is the app's colour, and still holds nothing ──────────
        //
        // This used to leave `LAYOUT_IN_DISPLAY_CUTOUT_MODE` alone so that nothing was drawn under the
        // camera. That part was right and is kept; what it cost was a 45px band of the *system's* black
        // above a `#17151B` app, which read as a bar the app had forgotten to paint.
        //
        // So the window now extends into the cutout (`SHORT_EDGES`), the root paints [Orbit.colors]'s
        // surface edge to edge, and the content inside is padded by exactly `WindowInsets.displayCutout` —
        // see `setContent` below. The band is the app's background and nothing else: no text, no touch
        // target, no pixel of a card sits behind the lens. Two halves, and neither is safe alone —
        // `SHORT_EDGES` without the padding would put the header under the camera.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode =
                    android.view.WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
        androidx.core.view.WindowCompat.setDecorFitsSystemWindows(window, false)
        androidx.core.view.WindowInsetsControllerCompat(window, window.decorView).apply {
            systemBarsBehavior =
                androidx.core.view.WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(androidx.core.view.WindowInsetsCompat.Type.systemBars())
        }

        val client = OrbitClient(applicationContext)

        // Already trusted a laptop? Then start the link now.
        //
        // Without this the service only ever started from the Trust button, so a phone that
        // was already paired sat there doing nothing until the user re-ran a pairing flow it
        // did not need. Being killed is the normal case (§3.4), and every restart of this
        // app was silently a re-pair prompt. Idempotent: startForegroundService on an already
        // running service just delivers another onStartCommand, which tolerates a null intent.
        if (client.hasAnyPinnedPeer()) {
            runCatching { startForegroundService(Intent(this, OrbitService::class.java)) }
                .onFailure { android.util.Log.w("Orbit", "could not start service: ${it.message}") }
        }

        setContent {
            // OrbitTheme, not MaterialTheme: the accent is shared with the desktop panel and must not be
            // replaced by the wallpaper's. See ui/Theme.kt for why dynamic colour is never called.
            OrbitTheme {
                // ── The soft keyboard moves the app, it does not cover it ──────────────
                //
                // Here, at the window root, rather than on each screen that has a field. Two symptoms
                // were reported separately — Media's search box and the Trackpad's type-to-laptop
                // field — and they are one cause: this window is edge-to-edge
                // (`setDecorFitsSystemWindows(false)` above), so the platform *reports* the keyboard as
                // an inset and leaves it to the app to make room. Nothing consumed it, so the keyboard
                // simply drew over whatever was there.
                //
                // `adjustResize` in the manifest is the other half and neither works alone: without it
                // the window pans instead of resizing, which fights this padding rather than feeding
                // it. With both, the inset animates and Compose follows the keyboard up and down.
                //
                // The root and not the Scaffold, because `OrbitApp` returns early for the full-screen
                // trackpad and that path has a text field too. One place that cannot be forgotten
                // beats three that can.
                //
                // The outer box paints the cutout band (see the window setup above); the inner one is
                // where content lives, and it starts below the camera. The keyboard padding stays on the
                // content box so the background never shows a seam as the keyboard animates.
                Box(Modifier.fillMaxSize().background(dev.orbit.companion.ui.Orbit.colors.surface)) {
                    Box(
                        Modifier.fillMaxSize()
                            .windowInsetsPadding(WindowInsets.displayCutout)
                            .imePadding()
                    ) {
                        OrbitApp(client)
                    }
                }
            }
        }
    }

    /**
     * Capture the clipboard for the laptop, at the only moment the platform permits it.
     *
     * This used to hang off `ON_RESUME` in the old More page, and it never worked once:
     * `ClipboardService` gates the read on WindowManager's focused uid, and input focus is
     * handed over *after* resume, so every attempt was refused. Measured 2026-08-21 —
     * three consecutive attempts, three `Denying clipboard access to dev.orbit.companion`
     * lines, while `dumpsys window` reported this very activity as `mCurrentFocus`.
     * [OrbitClipboard] carries the full note.
     *
     * Nothing else in this activity needs the focus callback, so the outcome is deliberately
     * dropped here: opening Orbit is the incidental route, and a toast on every launch
     * saying what the clipboard held would be noise. The two routes a user actually taps
     * report their outcome — see [ClipSendActivity].
     */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) OrbitClipboard.capture(applicationContext, haveWindowFocus = true)
    }
}
