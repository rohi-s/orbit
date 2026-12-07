package com.rohit.roomcontrol.widget

import android.content.Context
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.glance.GlanceId
import androidx.glance.GlanceModifier
import androidx.glance.GlanceTheme
import androidx.glance.action.ActionParameters
import androidx.glance.action.actionParametersOf
import androidx.glance.action.clickable
import androidx.glance.appwidget.GlanceAppWidget
import androidx.glance.appwidget.GlanceAppWidgetManager
import androidx.glance.appwidget.GlanceAppWidgetReceiver
import androidx.glance.appwidget.action.ActionCallback
import androidx.glance.appwidget.action.actionRunCallback
import androidx.glance.appwidget.cornerRadius
import androidx.glance.appwidget.provideContent
import androidx.glance.background
import androidx.glance.layout.Alignment
import androidx.glance.layout.Box
import androidx.glance.layout.Column
import androidx.glance.layout.ColumnScope
import androidx.glance.layout.Row
import androidx.glance.layout.Spacer
import androidx.glance.layout.fillMaxHeight
import androidx.glance.layout.fillMaxSize
import androidx.glance.layout.fillMaxWidth
import androidx.glance.layout.padding
import androidx.glance.layout.size
import androidx.glance.text.FontWeight
import androidx.glance.text.Text
import androidx.glance.text.TextAlign
import androidx.glance.text.TextStyle
import com.rohit.roomcontrol.Alarm
import com.rohit.roomcontrol.Api

// ---------------------------------------------------------------- shared

private const val PREFS = "roomcontrol"
private const val KEY_HOST = "host"
private const val DEFAULT_HOST = "192.168.1.20"

private val PathKey = ActionParameters.Key<String>("path")

private fun hostOf(context: Context): String =
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        .getString(KEY_HOST, DEFAULT_HOST) ?: DEFAULT_HOST

/**
 * Fires one command. Deliberately does NOT redraw the widget: a redraw on the
 * status variant would trigger a fresh network round-trip on every tap, and the
 * button-only variants have nothing to redraw.
 */
class CommandAction : ActionCallback {
    override suspend fun onAction(
        context: Context,
        glanceId: GlanceId,
        parameters: ActionParameters
    ) {
        val path = parameters[PathKey] ?: return
        runCatching { Api(hostOf(context)).command(path) }
    }
}

/** Redraw + refetch — the status header taps this. */
class RefreshAction : ActionCallback {
    override suspend fun onAction(context: Context, glanceId: GlanceId, parameters: ActionParameters) {
        StatusWidget().update(context, glanceId)
    }
}

/** Fills whatever cell it is given, with the label centred both ways. */
@Composable
private fun Btn(label: String, path: String, modifier: GlanceModifier) {
    Box(
        modifier = modifier
            .background(GlanceTheme.colors.secondaryContainer)
            .cornerRadius(12.dp)
            .clickable(actionRunCallback<CommandAction>(actionParametersOf(PathKey to path))),
        contentAlignment = Alignment.Center
    ) {
        Text(
            text = label,
            maxLines = 1,
            style = TextStyle(
                color = GlanceTheme.colors.onSecondaryContainer,
                fontSize = 13.sp,
                textAlign = TextAlign.Center
            )
        )
    }
}

/**
 * Both rows carry defaultWeight, so they split the available height instead of
 * hugging the top and leaving the rest of the widget as dead space.
 */
@Composable
private fun ColumnScope.ControlRows() {
    Row(modifier = GlanceModifier.fillMaxWidth().defaultWeight()) {
        Btn("Main", "/toggleRelay?relay=1", GlanceModifier.defaultWeight().fillMaxHeight())
        Spacer(GlanceModifier.size(6.dp))
        Btn("Night", "/toggleRelay?relay=2", GlanceModifier.defaultWeight().fillMaxHeight())
        Spacer(GlanceModifier.size(6.dp))
        Btn("Fan", "/toggleRelay?relay=3", GlanceModifier.defaultWeight().fillMaxHeight())
    }
    Spacer(GlanceModifier.size(6.dp))
    Row(modifier = GlanceModifier.fillMaxWidth().defaultWeight()) {
        Btn("Dim All", "/dim?mode=0", GlanceModifier.defaultWeight().fillMaxHeight())
        Spacer(GlanceModifier.size(6.dp))
        Btn("Undim", "/dim?mode=2", GlanceModifier.defaultWeight().fillMaxHeight())
        Spacer(GlanceModifier.size(6.dp))
        Btn("Fan Off", "/changeSpeed?speed=0", GlanceModifier.defaultWeight().fillMaxHeight())
    }
}

@Composable
private fun Shell(content: @Composable ColumnScope.() -> Unit) {
    GlanceTheme {
        Column(
            modifier = GlanceModifier
                .fillMaxSize()
                .background(GlanceTheme.colors.widgetBackground)
                .cornerRadius(16.dp)
                .padding(10.dp)
        ) { content() }
    }
}

// ------------------------------------------------- 1. controls, no network

/**
 * Buttons only. Touches the network solely when you press something, so it draws
 * instantly and can never show a stale or "offline" status line.
 */
class ControlsWidget : GlanceAppWidget() {
    override suspend fun provideGlance(context: Context, id: GlanceId) {
        provideContent { Shell { ControlRows() } }
    }
}

class ControlsWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = ControlsWidget()
}

// ------------------------------------------------- 2. controls + next timer

/** Same buttons, plus the next scheduled trigger. Tap the header to refresh. */
class StatusWidget : GlanceAppWidget() {
    override suspend fun provideGlance(context: Context, id: GlanceId) {
        // Widgets cannot poll continuously — the platform caps background refresh
        // at ~15 min — so this is fetched on draw, and the header is a manual refresh.
        val summary = fetchSummary(hostOf(context))
        provideContent {
            Shell {
                Row(
                    modifier = GlanceModifier
                        .fillMaxWidth()
                        .clickable(actionRunCallback<RefreshAction>()),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        "Room",
                        style = TextStyle(
                            color = GlanceTheme.colors.onSurface,
                            fontWeight = FontWeight.Medium,
                            fontSize = 14.sp
                        )
                    )
                    Spacer(GlanceModifier.defaultWeight())
                    Text(
                        summary,
                        style = TextStyle(
                            color = GlanceTheme.colors.onSurfaceVariant,
                            fontSize = 12.sp
                        )
                    )
                }
                Spacer(GlanceModifier.size(8.dp))
                ControlRows()
            }
        }
    }
}

class StatusWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = StatusWidget()
}

// ------------------------------------------------- 3. configurable single control

/**
 * One button that runs whichever command you picked when adding it, so several can
 * be placed for different controls instead of hardcoding one.
 *
 * Class names here stay "Light*" on purpose: the receiver's component name is the
 * provider's identity, and renaming it would orphan any widget already on a home
 * screen. Only the user-facing label changed.
 */
class LightWidget : GlanceAppWidget() {
    override suspend fun provideGlance(context: Context, id: GlanceId) {
        val appWidgetId = GlanceAppWidgetManager(context).getAppWidgetId(id)
        val (label, path) = readConfig(context, appWidgetId)

        provideContent {
            GlanceTheme {
                Box(
                    modifier = GlanceModifier
                        .fillMaxSize()
                        .background(GlanceTheme.colors.primaryContainer)
                        .cornerRadius(20.dp)
                        .padding(6.dp)
                        .clickable(
                            actionRunCallback<CommandAction>(actionParametersOf(PathKey to path))
                        ),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        label,
                        maxLines = 2,
                        style = TextStyle(
                            color = GlanceTheme.colors.onPrimaryContainer,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            textAlign = TextAlign.Center
                        )
                    )
                }
            }
        }
    }
}

class LightWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = LightWidget()
}

// ---------------------------------------------------------------- config store

private const val DEFAULT_LABEL = "Main Light"
private const val DEFAULT_PATH = "/toggleRelay?relay=1"

fun readConfig(context: Context, appWidgetId: Int): Pair<String, String> {
    val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    return Pair(
        p.getString("w_${appWidgetId}_label", DEFAULT_LABEL) ?: DEFAULT_LABEL,
        p.getString("w_${appWidgetId}_path", DEFAULT_PATH) ?: DEFAULT_PATH
    )
}

fun writeConfig(context: Context, appWidgetId: Int, label: String, path: String) {
    context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
        .putString("w_${appWidgetId}_label", label)
        .putString("w_${appWidgetId}_path", path)
        .apply()
}

/** Everything a single-control widget can be pointed at, grouped for the picker. */
val WIDGET_COMMANDS: List<Pair<String, List<Pair<String, String>>>> = listOf(
    "Lights" to listOf(
        "Main Light" to "/toggleRelay?relay=1",
        "Night Light" to "/toggleRelay?relay=2"
    ),
    "Fan" to listOf(
        "Fan Power" to "/toggleRelay?relay=3",
        "Fan Off" to "/changeSpeed?speed=0",
        "Speed 1" to "/changeSpeed?speed=1",
        "Speed 2" to "/changeSpeed?speed=2",
        "Speed 3" to "/changeSpeed?speed=3",
        "Speed 4" to "/changeSpeed?speed=4"
    ),
    "Scenes" to listOf(
        "Dim All" to "/dim?mode=0",
        "Dim Lights" to "/dim?mode=1",
        "Undim" to "/dim?mode=2"
    ),
    "Air Conditioner" to listOf(
        "AC Power" to "/ACcontrol?button=0",
        "AC Cool" to "/ACcontrol?button=6",
        "AC Dry" to "/ACcontrol?button=7",
        "AC Fan" to "/ACcontrol?button=8",
        "AC Temp +" to "/ACcontrol?button=3",
        "AC Temp -" to "/ACcontrol?button=4",
        "AC Fan Speed" to "/ACcontrol?button=9",
        "AC Sweep" to "/ACcontrol?button=1",
        "AC Turbo" to "/ACcontrol?button=2",
        "AC Timer" to "/ACcontrol?button=5",
        "AC Sleep" to "/ACcontrol?button=10",
        "AC Eco" to "/ACcontrol?button=11"
    ),
    "System" to listOf(
        "Wake PC" to "/wakeSystem"
    )
)

// ---------------------------------------------------------------- data

/** "in 6h 23m", or a short failure string. Never throws. */
private suspend fun fetchSummary(host: String): String = try {
    val api = Api(host)
    val status = api.status()
    if (status.sync == 0 || status.min < 0) {
        "no clock"
    } else {
        val next = nextTrigger(api.alarms(), status.min, status.dow)
        if (next == null) "no timers" else "in $next"
    }
} catch (e: Exception) {
    "offline"
}

private fun nextTrigger(alarms: List<Alarm>, nowMin: Int, dow: Int): String? {
    var best: Int? = null
    for (a in alarms) {
        if (a.en == 0) continue
        val slot = a.minuteOfDay
        var delta: Int? = null
        if (a.ot == 1) {
            var d = slot - nowMin
            if (d < 0) d += 1440
            delta = d
        } else {
            if (a.d == 0) continue
            for (k in 0..7) {
                val day = (dow + k) % 7
                if (a.d and (1 shl day) == 0) continue
                val d = k * 1440 + slot - nowMin
                if (d >= 0) { delta = d; break }
            }
        }
        val v = delta ?: continue
        val cur = best
        if (cur == null || v < cur) best = v
    }
    val m = best ?: return null
    val d = m / 1440
    val h = (m % 1440) / 60
    val mm = m % 60
    return when {
        d > 0 -> "${d}d ${h}h"
        h > 0 -> "${h}h ${mm}m"
        else -> "${mm}m"
    }
}
