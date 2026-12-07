package dev.orbit.lift.ui

import androidx.compose.animation.core.*
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.Metrics
import dev.orbit.lift.data.*
import java.time.LocalDate
import java.time.format.TextStyle
import java.util.Locale

/**
 * The first screen. Today's suggested exercises, the streak, and how long since each muscle.
 *
 * Nothing on this screen reports a shortfall. The split is an ordering, not a contract — two of
 * three chest exercises is a workout, and an app that says otherwise gets deleted in February.
 */
@Composable
fun TodayScreen(
    repo: Repo,
    today: LocalDate,
    revision: Int,
    onOpen: (Long) -> Unit,
    onAdd: () -> Unit,
    onSaved: () -> Unit,
) {
    val planned by remember(revision) { mutableStateOf(repo.today(today)) }
    val stats by remember(revision) { mutableStateOf(repo.stats(today)) }
    val lastByMuscle by remember(revision) { mutableStateOf(repo.lastTrainedByMuscle()) }
    val volumes by remember(revision) { mutableStateOf(repo.volumeByMuscle(today.minusDays(28))) }

    val setsToday = planned.sumOf { it.setsToday }
    val dayName = today.dayOfWeek.getDisplayName(TextStyle.FULL, Locale.ENGLISH)

    LazyColumn(
        Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.statusBars),
        contentPadding = PaddingValues(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 150.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        item {
            Column {
                Caption(dayName)
                Spacer(Modifier.height(4.dp))
                Text(
                    if (setsToday > 0) "Nice work" else "Let's go",
                    color = Ink.text, fontSize = 32.sp, fontWeight = FontWeight.Bold,
                )
            }
        }

        item { SessionClock(repo, today, revision, onSaved) }

        item { StreakCard(stats, today) }

        // The gap notice only appears when it is real. Returning from a long layoff is a state the
        // app should recognise, because the alternative is showing a PR that cannot be touched.
        val gap = stats.daysSinceLast
        if (gap != null && gap >= 15) {
            item { ComebackCard(gap) }
        }

        item {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                StatChip("SETS TODAY", "$setsToday", Modifier.weight(1f))
                StatChip("SESSIONS", "${stats.totalSessions}", Modifier.weight(1f))
                StatChip("TOTAL TONNAGE",
                    "${(stats.totalVolumeKg / 1000).toInt()}t", Modifier.weight(1f))
            }
        }

        item {
            Spacer(Modifier.height(2.dp))
            Caption("Today's plan")
        }

        items(planned, key = { it.exercise.id }) { p ->
            ExerciseRow(p, lastByMuscle[p.exercise.muscle], today) { onOpen(p.exercise.id) }
        }

        if (planned.isEmpty()) {
            item {
                Panel(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(20.dp)) {
                        Text("Rest day", color = Ink.text, fontWeight = FontWeight.Bold, fontSize = 17.sp)
                        Spacer(Modifier.height(4.dp))
                        Text("Nothing scheduled — but the split is only a suggestion. Add anything you like.",
                            color = Ink.textDim, fontSize = 13.sp)
                    }
                }
            }
        }

        // The split is a suggestion, so there has to be a way out of it. A legs day that turned
        // into triceps is an ordinary Wednesday, not an edge case.
        item { AddExerciseCard(onAdd) }

        if (volumes.isNotEmpty()) {
            item {
                Spacer(Modifier.height(6.dp))
                Caption("Last 28 days by muscle")
                Spacer(Modifier.height(8.dp))
                Panel(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        val top = volumes.maxOf { it.second }.takeIf { it > 0 } ?: 1.0
                        volumes.forEach { (muscle, v) ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text(muscle, color = Ink.textDim, fontSize = 12.sp,
                                    modifier = Modifier.width(78.dp))
                                MiniBar((v / top).toFloat(), Ink.accent, Modifier.weight(1f))
                                Spacer(Modifier.width(10.dp))
                                Text("${(v / 1000).let { String.format("%.1f", it) }}t",
                                    color = Ink.textFaint, fontFamily = NumberFont, fontSize = 11.sp)
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * Time in and time out.
 *
 * Deliberately two explicit taps rather than inferring a session from the first and last logged
 * set: logging happens in batches well after the work, so the timestamps would report when the
 * phone came out, not how long the gym took.
 */
@Composable
private fun SessionClock(repo: Repo, today: LocalDate, revision: Int, onSaved: () -> Unit) {
    val (startedAt, endedAt) = remember(revision) { repo.sessionTimes(today) }
    val median = remember(revision) { repo.medianSessionMinutes() }

    // Ticks only while a session is open; a finished or unstarted day recomposes never.
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(startedAt, endedAt) {
        while (startedAt != null && endedAt == null) {
            now = System.currentTimeMillis()
            kotlinx.coroutines.delay(1000)
        }
    }

    val running = startedAt != null && endedAt == null
    val elapsedMs = when {
        startedAt == null -> 0L
        endedAt != null -> endedAt - startedAt
        else -> now - startedAt
    }

    Panel(Modifier.fillMaxWidth(), radius = 22) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(40.dp), contentAlignment = Alignment.Center) {
                if (running) {
                    val t = rememberInfiniteTransition(label = "tick")
                    val a by t.animateFloat(0.25f, 0.6f,
                        infiniteRepeatable(tween(1000, easing = FastOutSlowInEasing), RepeatMode.Reverse),
                        label = "a")
                    Box(Modifier.size(40.dp)
                        .background(Ink.accent.copy(alpha = a * 0.3f), CircleShape))
                }
                Icon(Icons.Rounded.Timer, null,
                    tint = if (running) Ink.accent else Ink.textFaint, modifier = Modifier.size(20.dp))
            }
            Spacer(Modifier.width(13.dp))
            Column(Modifier.weight(1f)) {
                Text(
                    when {
                        startedAt == null -> "Not started"
                        running -> hms(elapsedMs)
                        else -> "${elapsedMs / 60000} min in the gym"
                    },
                    color = if (startedAt == null) Ink.textDim else Ink.text,
                    fontFamily = if (running) NumberFont else null,
                    fontWeight = FontWeight.Bold, fontSize = if (running) 22.sp else 15.sp,
                )
                Text(
                    when {
                        startedAt == null -> median?.let { "you usually train about $it min" } ?: "tap to start the clock"
                        running -> "started ${timeOf(startedAt)}"
                        else -> "${timeOf(startedAt)} – ${timeOf(endedAt!!)}"
                    },
                    color = Ink.textFaint, fontSize = 11.sp)
            }
            Spacer(Modifier.width(10.dp))
            when {
                startedAt == null -> ClockButton("Start", Ink.accent) { repo.startSession(today); onSaved() }
                running -> ClockButton("Finish", Ink.mint) { repo.endSession(today); onSaved() }
                else -> ClockButton("Reset", Ink.textFaint) { repo.clearSessionTimes(today); onSaved() }
            }
        }
    }
}

@Composable
private fun ClockButton(label: String, tint: Color, onClick: () -> Unit) {
    Surface(onClick = onClick, color = tint.copy(alpha = 0.16f), shape = RoundedCornerShape(14.dp)) {
        Text(label, color = tint, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp))
    }
}

private fun hms(ms: Long): String {
    val s = ms / 1000
    return if (s >= 3600) String.format("%d:%02d:%02d", s / 3600, (s % 3600) / 60, s % 60)
           else String.format("%d:%02d", s / 60, s % 60)
}

private fun timeOf(ms: Long): String =
    java.time.Instant.ofEpochMilli(ms).atZone(java.time.ZoneId.systemDefault())
        .format(java.time.format.DateTimeFormatter.ofPattern("HH:mm"))

@Composable
private fun AddExerciseCard(onAdd: () -> Unit) {
    Surface(
        onClick = onAdd,
        color = Color.Transparent,
        shape = RoundedCornerShape(20.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier
                .background(Ink.surface.copy(alpha = 0.55f), RoundedCornerShape(20.dp))
                .padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                Modifier.size(30.dp)
                    .background(Ink.accent.copy(alpha = 0.16f), androidx.compose.foundation.shape.CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                Icon(Icons.Rounded.Add, null, tint = Ink.accent, modifier = Modifier.size(17.dp))
            }
            Spacer(Modifier.width(13.dp))
            Column(Modifier.weight(1f)) {
                Text("Add exercise", color = Ink.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                Text("anything, whatever today's plan says", color = Ink.textFaint, fontSize = 11.sp)
            }
        }
    }
}

@Composable
private fun StreakCard(stats: Stats, today: LocalDate) {
    val alive = stats.currentStreak > 0
    Panel(Modifier.fillMaxWidth(), radius = 26) {
        Column(Modifier.padding(18.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                // Fixed 46.dp box, scaled by graphicsLayer. Animating `size` here made the halo
                // a layout participant, so every breath re-measured the row and nudged the number
                // and the caption beside it.
                Box(Modifier.size(46.dp), contentAlignment = Alignment.Center) {
                    if (alive) {
                        val t = rememberInfiniteTransition(label = "flame")
                        val s by t.animateFloat(0.92f, 1.08f,
                            infiniteRepeatable(tween(1500, easing = FastOutSlowInEasing), RepeatMode.Reverse),
                            label = "s")
                        Box(
                            Modifier
                                .size(46.dp)
                                .graphicsLayer { scaleX = s; scaleY = s }
                                .background(Ink.mint.copy(alpha = 0.14f), CircleShape))
                    }
                    Icon(Icons.Rounded.LocalFireDepartment, "streak",
                        tint = if (alive) Ink.mint else Ink.textFaint, modifier = Modifier.size(26.dp))
                }
                Spacer(Modifier.width(14.dp))
                Column(Modifier.weight(1f)) {
                    Row(verticalAlignment = Alignment.Bottom) {
                        AnimatedNumber(stats.currentStreak.toDouble(), decimals = 0,
                            color = if (alive) Ink.mint else Ink.textDim, size = 30)
                        Spacer(Modifier.width(6.dp))
                        Text(if (stats.currentStreak == 1) "week" else "weeks",
                            color = Ink.textDim, fontSize = 13.sp,
                            modifier = Modifier.padding(bottom = 4.dp))
                    }
                    Text("best ${stats.longestStreak} · counted per week, so a rest day is safe",
                        color = Ink.textFaint, fontSize = 11.sp)
                }
            }
            Spacer(Modifier.height(16.dp))
            Heatmap(stats.trainedDays, today, Modifier.fillMaxWidth().height(96.dp))
        }
    }
}

@Composable
private fun ComebackCard(gap: Int) {
    val pct = (Metrics.returnFactor(gap) * 100).toInt()
    Panel(Modifier.fillMaxWidth(), tint = Color(0xFF1B1526)) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Rounded.WavingHand, null, tint = Ink.gold, modifier = Modifier.size(22.dp))
            Spacer(Modifier.width(12.dp))
            Column {
                Text("Welcome back", color = Ink.text, fontWeight = FontWeight.Bold, fontSize = 15.sp)
                Text("$gap days off. Suggestions are set to about $pct% of your old working weight — " +
                     "build back up, don't chase the PR today.",
                    color = Ink.textDim, fontSize = 12.sp, lineHeight = 17.sp)
            }
        }
    }
}

@Composable
private fun StatChip(label: String, value: String, modifier: Modifier = Modifier) {
    Panel(modifier, radius = 18) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 14.dp)) {
            Text(value, color = Ink.text, fontFamily = NumberFont,
                fontWeight = FontWeight.Bold, fontSize = 20.sp)
            Spacer(Modifier.height(2.dp))
            Text(label, color = Ink.textFaint, fontSize = 9.sp, letterSpacing = 0.8.sp)
        }
    }
}

@Composable
private fun ExerciseRow(p: PlannedExercise, lastMuscle: LocalDate?, today: LocalDate, onClick: () -> Unit) {
    val done = p.setsToday > 0
    Surface(
        onClick = onClick,
        color = Color.Transparent,
        shape = RoundedCornerShape(20.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier
                .background(
                    Brush.horizontalGradient(
                        if (done) listOf(Ink.accent.copy(alpha = 0.16f), Ink.surface)
                        else listOf(Ink.surface, Ink.surface.copy(alpha = 0.85f))),
                    RoundedCornerShape(20.dp))
                .padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(p.exercise.name, color = Ink.text, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                Spacer(Modifier.height(3.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(p.exercise.muscle.uppercase(), color = Ink.textFaint,
                        fontSize = 9.sp, letterSpacing = 1.sp)
                    p.lastWeight?.let {
                        Text("  ·  last ${Metrics.oneDp(it)} kg", color = Ink.textDim, fontSize = 11.sp)
                    }
                    p.pr?.let {
                        Text("  ·  PR ${Metrics.oneDp(it)}", color = Ink.gold.copy(alpha = 0.75f), fontSize = 11.sp)
                    }
                }
            }
            if (done) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("${p.setsToday}", color = Ink.accent, fontFamily = NumberFont,
                        fontWeight = FontWeight.Bold, fontSize = 17.sp)
                    Text(" sets", color = Ink.accent.copy(alpha = 0.7f), fontSize = 11.sp)
                }
            } else {
                Icon(Icons.Rounded.ChevronRight, null, tint = Ink.textFaint)
            }
        }
    }
}
