package dev.orbit.lift.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalView
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.SwipeLeft
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.Metrics
import dev.orbit.lift.data.Exercise
import dev.orbit.lift.data.Repo
import java.time.LocalDate
import java.time.format.DateTimeFormatter

/**
 * Progress, per exercise.
 *
 * Replaces the spreadsheet's hand-built `EXERCISE_VIEW` pivot, which had to be maintained by hand
 * for every exercise worth watching. Here the chart is a consequence of the log, not a parallel
 * copy of it.
 */
@Composable
fun ProgressScreen(repo: Repo, today: LocalDate, revision: Int) {
    val all = remember(revision) { repo.exercises() }
    // Default to whatever has the most history — an empty chart is a bad first impression.
    var selected by remember(revision) {
        mutableStateOf(all.maxByOrNull { repo.history(it.id).size } ?: all.firstOrNull())
    }
    var muscle by remember { mutableStateOf<String?>(null) }
    val muscles = remember(all) { all.map { it.muscle }.distinct() }
    val visible = remember(all, muscle) { all.filter { muscle == null || it.muscle == muscle } }

    LazyColumn(
        Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.statusBars),
        contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 150.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Text("Progress", color = Ink.text, fontSize = 30.sp, fontWeight = FontWeight.Bold)
        }

        selected?.let { ex ->
            item {
                SwipeableChart(
                    repo = repo, selected = ex, revision = revision,
                    onChange = { selected = it },
                )
            }
        }

        item {
            Spacer(Modifier.height(4.dp))
            Row(Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Chip("All", muscle == null) { muscle = null }
                muscles.forEach { m -> Chip(m, muscle == m) { muscle = m } }
            }
        }

        items(visible, key = { it.id }) { ex ->
            val n = remember(ex.id, revision) { repo.history(ex.id).size }
            Surface(
                onClick = { selected = ex },
                color = if (selected?.id == ex.id) Ink.accent.copy(alpha = 0.14f) else Ink.surface,
                shape = RoundedCornerShape(16.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(Modifier.padding(14.dp), verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(ex.name, color = if (selected?.id == ex.id) Ink.accent else Ink.text,
                            fontSize = 14.sp, fontWeight = FontWeight.Medium)
                        Text(ex.muscle.uppercase(), color = Ink.textFaint, fontSize = 9.sp, letterSpacing = 1.sp)
                    }
                    Text(if (n == 0) "—" else "$n", color = Ink.textFaint,
                        fontFamily = NumberFont, fontSize = 12.sp)
                }
            }
        }
    }
}

/**
 * The chart card, swipeable between exercises **that have history**.
 *
 * Only recorded ones are in the swipe order. Paging through the other twenty-odd empty charts to
 * reach the next real one would make the gesture useless; anything unrecorded is still one tap away
 * in the list below, which is the right place to go looking for something new.
 */
@Composable
private fun SwipeableChart(
    repo: Repo,
    selected: Exercise,
    revision: Int,
    onChange: (Exercise) -> Unit,
) {
    val view = LocalView.current
    val recorded = remember(revision) { repo.recordedExercises() }
    val idx = recorded.indexOfFirst { it.id == selected.id }
    var dir by remember { mutableIntStateOf(0) }
    var drag by remember { mutableFloatStateOf(0f) }

    fun go(step: Int) {
        if (idx < 0 || recorded.isEmpty()) return
        val next = (idx + step + recorded.size) % recorded.size
        if (next != idx) {
            dir = step
            onChange(recorded[next])
            view.performHapticFeedback(android.view.HapticFeedbackConstants.KEYBOARD_TAP)
        }
    }

    Column {
        Box(
            Modifier.pointerInput(recorded, idx) {
                detectHorizontalDragGestures(
                    onDragEnd = {
                        // A quarter of the screen, so a vertical scroll that wanders sideways does
                        // not flip the exercise out from under the reader.
                        if (drag < -size.width / 4f) go(1)
                        else if (drag > size.width / 4f) go(-1)
                        drag = 0f
                    },
                    onDragCancel = { drag = 0f },
                    onHorizontalDrag = { _, d -> drag += d },
                )
            },
        ) {
            AnimatedContent(
                targetState = selected,
                transitionSpec = {
                    val w = if (dir >= 0) 1 else -1
                    (fadeIn(tween(200)) + slideInHorizontally(tween(260)) { it / 4 * w })
                        .togetherWith(fadeOut(tween(140)) + slideOutHorizontally(tween(200)) { -it / 4 * w })
                        .using(SizeTransform(clip = false))
                },
                label = "chartswipe",
            ) { ex ->
                ExerciseChartCard(repo, ex, revision)
            }
        }
        if (recorded.size > 1 && idx >= 0) {
            Spacer(Modifier.height(8.dp))
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Rounded.SwipeLeft, null, tint = Ink.textFaint, modifier = Modifier.size(13.dp))
                Spacer(Modifier.width(6.dp))
                Text("swipe · ${idx + 1} of ${recorded.size} with history",
                    color = Ink.textFaint, fontSize = 10.sp)
            }
        }
    }
}

@Composable
internal fun ExerciseChartCard(repo: Repo, ex: Exercise, revision: Int) {
    val hist = remember(ex.id, revision) { repo.history(ex.id) }
    val pr = remember(ex.id, revision) { repo.prFor(ex.id) }
    val best = remember(ex.id, revision) { repo.bestE1rm(ex.id) }
    val fmtD = remember { DateTimeFormatter.ofPattern("d MMM") }

    Panel(Modifier.fillMaxWidth(), radius = 24) {
        Column(Modifier.padding(18.dp)) {
            Text(ex.name, color = Ink.text, fontSize = 18.sp, fontWeight = FontWeight.Bold)
            Spacer(Modifier.height(2.dp))
            Text("${hist.size} sessions · ${ex.muscle}", color = Ink.textFaint, fontSize = 11.sp)

            Spacer(Modifier.height(16.dp))
            Row {
                Column(Modifier.weight(1f)) {
                    Caption("Best e1RM")
                    AnimatedNumber(best ?: 0.0, suffix = " kg", color = Ink.accent, size = 24)
                }
                Column(Modifier.weight(1f)) {
                    Caption("Heaviest")
                    AnimatedNumber(pr ?: 0.0, suffix = " kg", color = Ink.gold, size = 24)
                }
            }

            Spacer(Modifier.height(14.dp))
            ProgressChart(hist, Modifier.fillMaxWidth().height(150.dp))
            Spacer(Modifier.height(8.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                LegendDot(Ink.accent, "estimated 1RM")
                LegendDot(Ink.rose.copy(alpha = 0.6f), "volume")
            }

            if (hist.isNotEmpty()) {
                Spacer(Modifier.height(16.dp))
                Caption("Recent sessions")
                Spacer(Modifier.height(8.dp))
                hist.takeLast(5).reversed().forEach { h ->
                    Row(Modifier.fillMaxWidth().padding(vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Text(h.day.format(fmtD), color = Ink.textDim, fontSize = 12.sp,
                            modifier = Modifier.width(62.dp))
                        Text("${fmt(Metrics.oneDp(h.topWeight))} kg", color = Ink.text,
                            fontFamily = NumberFont, fontSize = 12.sp, modifier = Modifier.width(62.dp))
                        Text("e1RM ${fmt(Metrics.oneDp(h.bestE1rm))}", color = Ink.accent.copy(alpha = 0.8f),
                            fontFamily = NumberFont, fontSize = 11.sp, modifier = Modifier.weight(1f))
                        Text("${(h.volume / 1000).let { String.format("%.1f", it) }}t",
                            color = Ink.textFaint, fontFamily = NumberFont, fontSize = 11.sp)
                    }
                }
            }
        }
    }
}

@Composable
private fun LegendDot(color: Color, label: String) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(7.dp).background(color, CircleShape))
        Spacer(Modifier.width(5.dp))
        Text(label, color = Ink.textFaint, fontSize = 10.sp)
    }
}

@Composable
private fun Chip(label: String, on: Boolean, onClick: () -> Unit) {
    Surface(
        onClick = onClick,
        color = if (on) Ink.accent.copy(alpha = 0.18f) else Ink.surface,
        shape = CircleShape,
    ) {
        Text(label, color = if (on) Ink.accent else Ink.textDim,
            fontSize = 12.sp, fontWeight = if (on) FontWeight.SemiBold else FontWeight.Normal,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp))
    }
}
