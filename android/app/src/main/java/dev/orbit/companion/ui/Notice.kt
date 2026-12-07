package dev.orbit.companion.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Two lines on the card that caused them — the replacement for a paragraph-long snackbar.
 *
 * The WAKE button used to answer a failure with a two-line snackbar that had to be read in the four
 * seconds before it left, held open for eight because it could not be. That was the right *content* in
 * the wrong container: a snackbar is for something transient about the app as a whole, and this is a
 * standing fact about one button — the ESP is on 192.168.1.x and this phone is not.
 *
 * So the notice appears **on the card**, stays until it stops being true, and is compact enough not to
 * shove the layout about: a headline of three or four words, and one line of the two addresses that are
 * the whole diagnosis. Tabular figures on the detail line for the reason `Theme.kt` gives — two dotted
 * quads compared by eye want their digits in columns.
 *
 * Honesty rule this exists to keep: [headline] must be a *fact*, never a euphemism. "Not on the ESP's
 * network" is what happened. "Something went wrong" would not be.
 */
enum class NoticeKind { WARNING, OK }

@Composable
fun InlineNotice(
    visible: Boolean,
    headline: String,
    detail: String?,
    kind: NoticeKind = NoticeKind.WARNING,
    /** Tapping dismisses. Standing facts get null and stay put until they stop being true. */
    onDismiss: (() -> Unit)? = null,
    modifier: Modifier = Modifier,
) {
    val c = Orbit.colors
    val ink = when (kind) {
        NoticeKind.WARNING -> c.warning
        NoticeKind.OK -> c.okText
    }
    val ground = when (kind) {
        NoticeKind.WARNING -> c.warning.copy(alpha = 0.14f)
        NoticeKind.OK -> c.okSoft
    }
    AnimatedVisibility(
        visible = visible,
        // Grows into the card rather than being revealed by a fade in place: the card is getting taller,
        // and animating only the opacity would make the content below jump on frame one. EXPAND, not
        // MORPH — this is something coming into existence. Opacity gets the non-overshoot curve because
        // it is clamped, exactly as `components.js::spring` documents.
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH)) +
            fadeOut(orbitSpec(OrbitMotion.TAP, overshoot = false)),
        modifier = modifier,
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(ground, RoundedCornerShape(Orbit.radii.tile))
                .then(if (onDismiss != null) Modifier.clickable(onClick = onDismiss) else Modifier)
                .padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // A dot, not a glyph. The semantic colour is the whole signal, and the icon set is a 20×20
            // line set — a warning triangle drawn at 8dp would be four grey pixels.
            Box(Modifier.size(8.dp).background(ink, RoundedCornerShape(Orbit.radii.pill)))
            Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                Text(
                    headline,
                    fontSize = 12.5f.sp,
                    fontWeight = FontWeight.Bold,
                    color = ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (detail != null) {
                    Text(
                        detail,
                        style = Orbit.type.metricSmall.tnum(),
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

/**
 * What the ESP's three outcomes look like as a notice.
 *
 * One place, because the WAKE button and the Lights screen talk to the same device over the same two
 * `Actuation::None` endpoints and must not describe the same failure in two different ways.
 */
data class EspNotice(val headline: String, val detail: String?, val kind: NoticeKind)

fun espNotice(result: EspLink.Result, sentHeadline: String): EspNotice = when (result) {
    is EspLink.Result.Sent -> EspNotice(
        headline = sentHeadline,
        detail = result.body.takeIf { it.isNotBlank() }?.take(80),
        kind = NoticeKind.OK,
    )
    is EspLink.Result.Refused -> EspNotice(
        // Reached and refused is genuinely good news about the network and bad news about the firmware,
        // and 404 is the *expected* answer for /api/state on the shipped build — `esp.rs` says so in as
        // many words — so it must not be dressed as a fault.
        headline = if (result.http == 404) "This firmware has no such endpoint" else "The ESP refused",
        detail = "reached it, and it answered HTTP ${result.http}",
        kind = NoticeKind.WARNING,
    )
    is EspLink.Result.Unreachable -> EspNotice(
        headline = "Not on the ESP's network",
        // The two addresses and nothing else. No stack trace, no exception message: the socket timeout
        // that produced this says "failed to connect", which is true and useless, while the third octet
        // differing is the entire explanation.
        detail = result.phoneIp?.let { "this phone $it  →  esp ${result.host}" }
            ?: "this phone has no IPv4 address  →  esp ${result.host}",
        kind = NoticeKind.WARNING,
    )
}
