package dev.orbit.companion.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.lerp
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.lerp
import androidx.compose.ui.unit.toSize
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * The cover flying from Home's now-playing card to the Media screen's.
 *
 * Asked for on 2026-09-25 as "shared-element media card". Tapping what is playing on Home already takes
 * you to Media; this makes the 44dp cover on Home *become* the 76dp one there, so the two screens read as
 * one thing seen closer rather than as two places.
 *
 * ## Why not `SharedTransitionLayout`
 *
 * Compose 1.7 has one, and it was the first thing reached for. It matches an element leaving one
 * `AnimatedVisibilityScope` with one entering another — navigation's model, where one destination
 * replaces the other. Home and Media are not that: they are neighbouring pages of one `HorizontalPager`,
 * both on screen for the whole slide, neither entering or leaving, and the pager does not compose Media
 * at all until the slide has begun. Forcing them into visibility scopes would mean wrapping two live
 * pages in fake enter/exit transitions for the sake of one tile.
 *
 * So it is done the direct way, the same way the platform's own shared elements were drawn before there
 * was an API for it: both tiles report where they are, the originals go invisible for the flight, and an
 * overlay above the pager draws the cover travelling between them.
 *
 * ## How it stays exact
 *
 * * Both ends are read **live**, every frame. Home's tile is sliding out with its page and Media's is
 *   sliding in with its own; aiming at where the landing tile will rest would mean computing the pager's
 *   geometry and being wrong the day a page gains a margin. The cover is always the blend of where the
 *   two tiles actually *are*, so at the start it sits exactly on Home's and at the end exactly on Media's.
 * * The originals are hidden only while the overlay has a bitmap to draw ([ArtLoader.peek]), so there is
 *   never a frame with no cover on screen. No art, or art not loaded yet, and there is simply no flight —
 *   the page slides as it always did.
 * * Hidden with `graphicsLayer { alpha }` in a lambda, so the flight invalidates two layers per frame and
 *   recomposes nothing.
 * * Reduced motion, and there is no flight at all: [start] is not called.
 */
@Stable
internal class ArtFlight {
    /** Home's tile, in root coordinates, live. */
    internal var from by mutableStateOf<Rect?>(null)
    /** Plain, not state: written in composition, read once on tap. */
    internal var fromUrl: String? = null

    /** Media's tile, in root coordinates, live. State, because the overlay aims at it every frame. */
    internal var to by mutableStateOf<Rect?>(null)

    internal var image by mutableStateOf<ImageBitmap?>(null)
        private set
    private val progress = Animatable(0f)

    /** True while the overlay is drawing — the two real tiles are invisible for exactly this long. */
    val flying: Boolean get() = image != null

    /**
     * Fly from Home's tile to Media's. Returns immediately; the caller starts the page scroll alongside.
     *
     * [settled] is the pager being at rest: the overlay stays up until both the flight and the slide have
     * finished, so the hand-back to the real tile happens with nothing moving.
     */
    fun start(scope: CoroutineScope, settled: () -> Boolean) {
        val bitmap = ArtLoader.peek(fromUrl) ?: return
        if (from == null || image != null) return
        // Forget where Media's tile was last seen: that is wherever it was when its page was last
        // disposed, usually off the right edge. Until it reports again the cover holds on Home's tile.
        to = null
        scope.launch {
            progress.snapTo(0f)
            image = bitmap
            try {
                // The pager composes Media only once the slide has begun. If its tile has not appeared
                // within a few frames there is nothing to land on (nothing playing there, say), and the
                // honest thing is to hand the cover straight back.
                var waited = 0
                while (to == null && waited++ < 8) withFrameNanos { }
                if (to == null) return@launch
                progress.animateTo(
                    1f,
                    tween(OrbitMotion.EXPAND + OrbitMotion.FRAME_MS * 4, easing = OrbitMotion.EaseOutQuad),
                )
                // The pager's spring can outlast the tween by a few frames; hand back only at rest. Capped,
                // because a finger that grabs the pager mid-flight keeps it "in progress" indefinitely.
                var frames = 0
                while (!settled() && frames++ < 40) withFrameNanos { }
            } finally {
                image = null
            }
        }
    }

    /** Where the cover is now, or null before Media's tile has been laid out once. */
    internal fun rect(): Rect? {
        val a = from ?: return null
        val b = to ?: return a
        return lerp(a, b, progress.value)
    }

    internal fun fraction(): Float = progress.value
}

internal val LocalArtFlight = staticCompositionLocalOf<ArtFlight?> { null }

/**
 * Where a tile is, **not** clipped to what is visible.
 *
 * `boundsInRoot()` was used first and is wrong here: it clips to every ancestor, so a tile on a page that
 * is still off the edge of the pager reports an empty rect at the origin. The cover then shrank toward
 * the top-left corner for the first half of the slide and only turned toward Media's tile once that
 * tile was on screen — seen in a screen recording, frame by frame. Unclipped, both ends are always real
 * places, and since the two pages move together the cover rides with them and simply rises.
 */
private fun unclipped(c: androidx.compose.ui.layout.LayoutCoordinates): Rect =
    Rect(c.positionInRoot(), c.size.toSize())

/** On Home's tile: report where it is, and vanish while the overlay is drawing it. */
@Composable
internal fun Modifier.artFlightSource(url: String?): Modifier {
    val flight = LocalArtFlight.current ?: return this
    flight.fromUrl = url
    return this
        .onGloballyPositioned { flight.from = unclipped(it) }
        .graphicsLayer { alpha = if (flight.flying) 0f else 1f }
}

/** On Media's tile: the landing spot, reported on every layout so the overlay can follow the slide. */
@Composable
internal fun Modifier.artFlightTarget(): Modifier {
    val flight = LocalArtFlight.current ?: return this
    return this
        .onGloballyPositioned { flight.to = unclipped(it) }
        .graphicsLayer { alpha = if (flight.flying) 0f else 1f }
}

/**
 * The cover in flight, drawn above everything. Place it last in a full-size `Box` over the pager.
 *
 * The corner radius travels with the size — 11dp on Home's 44dp tile, 16dp on Media's 76dp one, the
 * two values `ArtTile` uses — so the shape arrives as the tile it lands on rather than snapping.
 */
@Composable
internal fun ArtFlightOverlay(flight: ArtFlight) {
    var origin by androidx.compose.runtime.remember { mutableStateOf(Offset.Zero) }
    val density = LocalDensity.current
    // The container is always composed, and only the cover inside it comes and goes. It used to be created
    // with the flight, so its origin was measured *after* its first frame — and for those frames the cover
    // was placed as though the overlay began at the top of the screen, 100 px (this phone's camera cutout)
    // below Home's tile. Measured on the device from a screen recording. An empty box draws nothing and
    // takes no touches, so keeping it costs nothing.
    Box(Modifier.fillMaxSize().onGloballyPositioned { origin = it.positionInRoot() }) {
        val image = flight.image ?: return@Box
        Image(
            bitmap = image,
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier
                // Size and position both from the layout phase, read from the flight each frame.
                .layout { measurable, _ ->
                    val r = flight.rect() ?: Rect.Zero
                    val w = r.width.toInt().coerceAtLeast(1)
                    val h = r.height.toInt().coerceAtLeast(1)
                    val placeable = measurable.measure(Constraints.fixed(w, h))
                    layout(w, h) {
                        placeable.place((r.left - origin.x).toInt(), (r.top - origin.y).toInt())
                    }
                }
                .graphicsLayer {
                    val corner = with(density) { lerp(11.dp, 16.dp, flight.fraction()).toPx() }
                    shape = RoundedCornerShape(corner)
                    clip = true
                },
        )
    }
}
