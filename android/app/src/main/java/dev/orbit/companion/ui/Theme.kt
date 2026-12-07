package dev.orbit.companion.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Orbit's design system for the phone — one accent shared with the laptop, and nothing decorative.
 *
 * Every value here comes from somewhere. The accent ramp and the phone geometry are from the approved
 * design (`design/Tokens.dc.html`, `design/Phone.dc.html`); the four semantic colours and the radii are
 * lifted **unchanged** from the desktop's shipped `extension/stylesheet.css`, because the two surfaces
 * are one product and a green that means "connected" on the laptop must be the same green here. Picking
 * a nicer green for the phone would make the pair look like two apps by two people.
 *
 * ## Dynamic colour is off, deliberately
 *
 * Material You would replace [OrbitColors.accent] with one sampled from the wallpaper. That is a good
 * default for an app that stands alone and the wrong one for this app: the entire point of choosing a
 * single violet was that the phone and the desktop panel agree on what "active" looks like, and a
 * wallpaper-derived accent would break that agreement on every device and every wallpaper change. So
 * `dynamicColorScheme` is never called, and this file is the only source of colour.
 *
 * ## Tabular numerals are not a flourish
 *
 * The desktop stylesheet sets `font-feature-settings: "tnum"` on every changing value for one measured
 * reason: proportional digits are different widths, so a ticking position or a latency figure makes the
 * text around it shuffle sideways several times a second. [tnum] is the Compose equivalent, and
 * [OrbitType.metric] / [OrbitType.metricSmall] are it pre-applied. Static prose does *not* get it —
 * tabular digits inside a sentence look loose.
 */
@Immutable
data class OrbitColors(
    /** The single Orbit accent. `#7C3AED` on light, `#A78BFA` on dark — the same violet as the panel. */
    val accent: Color,
    /** Pressed and hover. `#5B21B6`. */
    val accentDim: Color,
    /** Accent as *text* — the base violet is too dark to read on the dark surface. */
    val accentText: Color,
    /** A wash of accent behind a card, at the design's 10% (light) / 14% (dark). */
    val accentSoft: Color,
    /** A hairline of accent, for the one-of-many outline the design uses on a selected row. */
    val accentLine: Color,

    val surface: Color,
    /** A card sitting on [surface]. The design's `card`, not Material's surface-variant. */
    val card: Color,
    /** A circular icon button's ground. The design's `chip`. */
    val chip: Color,
    val fg: Color,
    /** Secondary text. Every caption, every unit label. */
    val dim: Color,
    val line: Color,
    /** The unfilled part of a progress or volume track. */
    val track: Color,

    // The four semantic colours, byte-for-byte from extension/stylesheet.css.
    /** `#3fb950` — connected, ok, granted. */
    val connected: Color,
    /** `#d29922` — disconnected, warning, WIP. */
    val warning: Color,
    /** `#ff7b72` — urgent, failed. */
    val urgent: Color,
    /** `#6e7681` — no daemon at all, which is a different fact from "disconnected". */
    val noDaemon: Color,
    /** [connected] at chip strength, and a readable ink to sit on it. */
    val okSoft: Color,
    val okText: Color,

    /** The album-art placeholder. Marked as a placeholder, because the payload carries no art. */
    val artBg: Color,
    val artLine: Color,
)

/**
 * Corner radii, measured from the desktop stylesheet so the two surfaces agree.
 *
 * The five desktop values are [row], [tile], [island], [ring] and [pill]. The phone's cards are larger
 * — 16–24dp per the design — because a 12dp card reads as cramped at 411dp wide where it reads as right
 * in a 380px panel.
 */
@Immutable
data class OrbitRadii(
    /** 6dp — clipboard and notification rows. */
    val row: Dp = 6.dp,
    /** 12dp — quick-settings tiles on the laptop. */
    val tile: Dp = 12.dp,
    /** 14dp — the island itself. */
    val island: Dp = 14.dp,
    /** 16dp — the call ring, and the phone's square WAKE button. */
    val ring: Dp = 16.dp,
    /** Fully rounded: media buttons, action chips, the nav pill. */
    val pill: Dp = 999.dp,
    /** A phone card. */
    val card: Dp = 20.dp,
    /** The phone's lead card — the status block Home opens with. */
    val hero: Dp = 22.dp,
    /** The largest the design uses, on Media's now-playing block. */
    val heroLarge: Dp = 24.dp,
)

/** Pre-tabularised styles for the values that change while you are looking at them. */
@Immutable
data class OrbitType(
    /** A headline figure: latency, battery, transport. */
    val metric: TextStyle,
    /** A figure inside a caption: `2:32 / 7:58`. */
    val metricSmall: TextStyle,
    /** A section heading — uppercase, tracked out, dim. */
    val section: TextStyle,
)

/** `font-feature-settings: "tnum"`, for a style that is not one of [OrbitType]'s. */
fun TextStyle.tnum(): TextStyle = copy(fontFeatureSettings = "tnum")

private val LightColors = OrbitColors(
    accent = Color(0xFF7C3AED),
    accentDim = Color(0xFF5B21B6),
    accentText = Color(0xFF7C3AED),
    accentSoft = Color(0x1A7C3AED),
    accentLine = Color(0x597C3AED),
    surface = Color(0xFFFDFBFF),
    card = Color(0xFFF3EFF8),
    chip = Color(0x0D000000),
    fg = Color(0xFF1C1A20),
    dim = Color(0xFF6B6672),
    line = Color(0x17000000),
    track = Color(0x1F000000),
    connected = Color(0xFF3FB950),
    warning = Color(0xFFD29922),
    urgent = Color(0xFFFF7B72),
    noDaemon = Color(0xFF6E7681),
    okSoft = Color(0x243FB950),
    okText = Color(0xFF237C39),
    artBg = Color(0x08000000),
    artLine = Color(0x26000000),
)

private val DarkColors = OrbitColors(
    accent = Color(0xFFA78BFA),
    accentDim = Color(0xFF5B21B6),
    accentText = Color(0xFFA78BFA),
    accentSoft = Color(0x24A78BFA),
    accentLine = Color(0x73A78BFA),
    surface = Color(0xFF17151B),
    card = Color(0xFF221F28),
    chip = Color(0x14FFFFFF),
    fg = Color(0xFFE8E3EE),
    dim = Color(0xFFA09AA9),
    line = Color(0x17FFFFFF),
    track = Color(0x24FFFFFF),
    connected = Color(0xFF3FB950),
    warning = Color(0xFFD29922),
    urgent = Color(0xFFFF7B72),
    noDaemon = Color(0xFF6E7681),
    okSoft = Color(0x2E3FB950),
    okText = Color(0xFF5ED17A),
    artBg = Color(0x0AFFFFFF),
    artLine = Color(0x2EFFFFFF),
)

private val LocalOrbitColors = staticCompositionLocalOf { DarkColors }
private val LocalOrbitRadii = staticCompositionLocalOf { OrbitRadii() }
private val LocalOrbitType = staticCompositionLocalOf {
    // Never read: OrbitTheme always provides. A default is required by the API and this one is the
    // dark palette's, so a mistake shows up as the wrong colour rather than as a crash.
    orbitType(DarkColors)
}

private fun orbitType(c: OrbitColors) = OrbitType(
    metric = TextStyle(
        fontSize = 17.sp, fontWeight = FontWeight.Bold, color = c.fg, fontFeatureSettings = "tnum",
    ),
    metricSmall = TextStyle(
        fontSize = 11.5f.sp, color = c.dim, fontFeatureSettings = "tnum",
    ),
    section = TextStyle(
        fontSize = 12.sp, fontWeight = FontWeight.Medium, color = c.dim, letterSpacing = 1.2f.sp,
    ),
)

/** The tokens, reachable from any composable inside [OrbitTheme]. */
object Orbit {
    val colors: OrbitColors
        @Composable @ReadOnlyComposable get() = LocalOrbitColors.current
    val radii: OrbitRadii
        @Composable @ReadOnlyComposable get() = LocalOrbitRadii.current
    val type: OrbitType
        @Composable @ReadOnlyComposable get() = LocalOrbitType.current
}

/**
 * Wrap the whole app. Provides both Orbit's own tokens and a Material 3 scheme derived from them, so
 * stock components — `Slider`, `NavigationBar`, `Button` — come out accented without being told.
 */
@Composable
fun OrbitTheme(
    dark: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val c = if (dark) DarkColors else LightColors

    // Hand-built from `c`, never `dynamicDarkColorScheme(context)`. See the file header: a
    // wallpaper-derived accent would silently un-share the one colour the phone and the laptop agree on.
    val scheme = if (dark) {
        darkColorScheme(
            primary = c.accent,
            onPrimary = Color(0xFF1B1024),
            primaryContainer = c.accentSoft,
            onPrimaryContainer = c.accentText,
            secondary = c.accent,
            background = c.surface,
            onBackground = c.fg,
            surface = c.surface,
            onSurface = c.fg,
            surfaceVariant = c.card,
            onSurfaceVariant = c.dim,
            outline = c.dim,
            outlineVariant = c.line,
            error = c.urgent,
        )
    } else {
        lightColorScheme(
            primary = c.accent,
            onPrimary = Color.White,
            primaryContainer = c.accentSoft,
            onPrimaryContainer = c.accentDim,
            secondary = c.accent,
            background = c.surface,
            onBackground = c.fg,
            surface = c.surface,
            onSurface = c.fg,
            surfaceVariant = c.card,
            onSurfaceVariant = c.dim,
            outline = c.dim,
            outlineVariant = c.line,
            error = c.urgent,
        )
    }

    androidx.compose.runtime.CompositionLocalProvider(
        LocalOrbitColors provides c,
        LocalOrbitRadii provides OrbitRadii(),
        LocalOrbitType provides orbitType(c),
    ) {
        MaterialTheme(
            colorScheme = scheme,
            // Roboto Flex is the design's face and is not shipped in the APK; Android's default *is*
            // Roboto, so leaving the family unset gets the right shape without a 400 KB asset. The one
            // thing the default typography does not carry is tabular numerals, and those are opted into
            // per-value through OrbitType rather than forced on all text — see the file header.
            typography = Typography(),
            content = content,
        )
    }
}
