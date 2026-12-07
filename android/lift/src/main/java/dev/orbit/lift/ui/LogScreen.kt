package dev.orbit.lift.ui

import android.view.HapticFeedbackConstants
import androidx.compose.animation.*
import androidx.compose.animation.core.*
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.Metrics
import dev.orbit.lift.data.Repo
import dev.orbit.lift.data.SetDraft
import java.time.LocalDate
import java.time.temporal.ChronoUnit

/**
 * Logging. Every set for one exercise, on one screen, saved once.
 *
 * ## Why a grid and not a set-at-a-time flow with a rest timer
 *
 * From the user, and it overturned the original design: *"i rest, and sometime i come after
 * completing 2 or 3 set to track all the sets value... looking at screen a lot is what tires the
 * brain."* So the app is not opened between sets — it is opened once, after two or three of them.
 * A rest timer would be timing something nobody is watching.
 *
 * That also explains the 116-second median gap between rows in the old spreadsheet: it was never
 * rest, it was batching.
 *
 * Every field arrives pre-filled from the last session, so the common case is: glance, change the
 * one number that moved, save. Steppers rather than the keyboard, because this happens at 6 a.m.
 * with one hand.
 */
@Composable
fun LogScreen(repo: Repo, exerciseId: Long, today: LocalDate, onDone: () -> Unit) {
    val view = LocalView.current
    val ex = remember(exerciseId) { repo.exercise(exerciseId) } ?: return
    val last = remember(exerciseId) { repo.lastTime(exerciseId, today) }
    val pr = remember(exerciseId) { repo.prFor(exerciseId) }
    val existing = remember(exerciseId) { repo.setsFor(exerciseId, today) }

    // Pre-fill: what is already logged today wins, then last session, then a blank three rows.
    val drafts = remember(exerciseId) {
        mutableStateListOf<SetDraft>().apply {
            when {
                existing.isNotEmpty() -> existing.forEach {
                    add(SetDraft(it.reps.toString(), fmt(it.weight),
                        it.dropReps?.toString() ?: "", it.dropWeight?.let(::fmt) ?: "", it.id))
                }
                last != null -> {
                    // Backed off after a long layoff. Showing January's working weight on the first
                    // morning back is worse than showing nothing.
                    val gap = ChronoUnit.DAYS.between(last.day, today).toInt()
                    val f = Metrics.returnFactor(gap)
                    last.sets.forEach {
                        add(SetDraft(it.reps.toString(), fmt(Metrics.toPlate(it.weight * f))))
                    }
                }
                else -> repeat(3) { add(SetDraft("10", "")) }
            }
        }
    }
    var note by remember(exerciseId) { mutableStateOf(existing.firstOrNull()?.note ?: "") }
    var showNote by remember { mutableStateOf(false) }
    // Rendered as an overlay rather than a separate destination on purpose: leaving this screen
    // would drop `drafts`, and losing half-entered sets to a curious tap is unforgivable.
    var showHistory by remember(exerciseId) { mutableStateOf(false) }
    var confirmDelete by remember(exerciseId) { mutableStateOf(false) }

    // Live PR check across whatever is currently typed.
    val bestTyped = drafts.mapNotNull { it.weight.trim().replace(',', '.').toDoubleOrNull() }.maxOrNull() ?: 0.0
    val isPr = pr != null && bestTyped > pr
    val isFirstEver = pr == null && bestTyped > 0

    androidx.activity.compose.BackHandler(enabled = showHistory) { showHistory = false }

    Box(Modifier.fillMaxSize()) {
        Column(
            Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState())
                .windowInsetsPadding(WindowInsets.statusBars)
                .padding(start = 20.dp, end = 20.dp, top = 18.dp, bottom = 130.dp)
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(onClick = onDone, color = Ink.surface, shape = CircleShape) {
                    Icon(Icons.Rounded.ArrowBack, "back", tint = Ink.textDim,
                        modifier = Modifier.padding(9.dp).size(20.dp))
                }
                Spacer(Modifier.width(14.dp))
                Column(Modifier.weight(1f)) {
                    Caption(ex.muscle)
                    Text(ex.name, color = Ink.text, fontSize = 22.sp,
                        fontWeight = FontWeight.Bold, lineHeight = 26.sp)
                }
                // Only when the day already holds this exercise. Nothing to remove otherwise, and
                // an always-present delete button invites the accident it is meant to undo.
                if (existing.isNotEmpty()) {
                    Surface(onClick = { confirmDelete = true }, color = Color.Transparent, shape = CircleShape) {
                        Icon(Icons.Rounded.DeleteOutline, "remove from today",
                            tint = Ink.textFaint, modifier = Modifier.padding(8.dp).size(20.dp))
                    }
                }
            }

            Spacer(Modifier.height(16.dp))

            // Last time, and the PR, side by side. The two numbers worth knowing before a set.
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Panel(Modifier.weight(1f).clickable { showHistory = true }, radius = 18) {
                    Column(Modifier.padding(14.dp)) {
                        Caption("Last time")
                        Spacer(Modifier.height(5.dp))
                        if (last == null) {
                            Text("first time", color = Ink.textDim, fontSize = 14.sp)
                        } else {
                            Text(last.sets.joinToString("   ") { "${it.reps}x${fmt(it.weight)}" },
                                color = Ink.text, fontFamily = NumberFont, fontSize = 13.sp)
                            Spacer(Modifier.height(3.dp))
                            val gap = ChronoUnit.DAYS.between(last.day, today)
                            Text(if (gap == 0L) "today" else "$gap days ago",
                                color = Ink.textFaint, fontSize = 10.sp)
                        }
                    }
                }
                Panel(Modifier.weight(1f).clickable { showHistory = true }, radius = 18) {
                    Column(Modifier.padding(14.dp)) {
                        Caption("Personal best")
                        Spacer(Modifier.height(5.dp))
                        Text(pr?.let { "${fmt(it)} kg" } ?: "—",
                            color = if (isPr) Ink.gold else Ink.text,
                            fontFamily = NumberFont, fontWeight = FontWeight.Bold, fontSize = 17.sp)
                        Spacer(Modifier.height(3.dp))
                        Text(repo.bestE1rm(exerciseId)?.let { "e1RM ${fmt(Metrics.oneDp(it))}" } ?: "no history",
                            color = Ink.textFaint, fontSize = 10.sp)
                    }
                }
            }

            Spacer(Modifier.height(20.dp))
            Row(verticalAlignment = Alignment.CenterVertically) {
                Caption("Sets")
                Spacer(Modifier.weight(1f))
                AnimatedVisibility(isPr || isFirstEver, enter = fadeIn() + scaleIn()) {
                    Row(
                        Modifier
                            .background(Ink.gold.copy(alpha = 0.16f), CircleShape)
                            .padding(horizontal = 10.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(Icons.Rounded.EmojiEvents, null, tint = Ink.gold, modifier = Modifier.size(13.dp))
                        Spacer(Modifier.width(5.dp))
                        Text(if (isPr) "NEW PR" else "FIRST", color = Ink.gold,
                            fontSize = 10.sp, fontWeight = FontWeight.Bold, letterSpacing = 0.8.sp)
                    }
                }
            }
            Spacer(Modifier.height(10.dp))

            drafts.forEachIndexed { i, d ->
                key(i) {
                    SetRow(
                        index = i + 1,
                        draft = d,
                        prWeight = pr,
                        onChange = { drafts[i] = it },
                        onRemove = if (drafts.size > 1) ({ drafts.removeAt(i) }) else null,
                    )
                    Spacer(Modifier.height(8.dp))
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                GhostButton("Add set", Icons.Rounded.Add, Modifier.weight(1f)) {
                    val lastRow = drafts.lastOrNull()
                    drafts.add(SetDraft(lastRow?.reps ?: "10", lastRow?.weight ?: ""))
                    view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                }
                GhostButton(if (showNote) "Hide note" else "Note", Icons.Rounded.EditNote, Modifier.weight(1f)) {
                    showNote = !showNote
                }
            }

            AnimatedVisibility(showNote) {
                Column {
                    Spacer(Modifier.height(10.dp))
                    Panel(Modifier.fillMaxWidth(), radius = 16) {
                        BasicTextField(
                            value = note, onValueChange = { note = it },
                            textStyle = TextStyle(color = Ink.text, fontSize = 14.sp),
                            cursorBrush = SolidColor(Ink.accent),
                            decorationBox = { inner ->
                                Box(Modifier.padding(14.dp)) {
                                    if (note.isEmpty())
                                        Text("form, drop sets, how it felt…",
                                            color = Ink.textFaint, fontSize = 14.sp)
                                    inner()
                                }
                            },
                            modifier = Modifier.fillMaxWidth(),
                        )
                    }
                }
            }
        }

        // Save, pinned. One button for the whole exercise.
        Box(
            Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .background(Brush.verticalGradient(listOf(Color.Transparent, Ink.bg, Ink.bg)))
                .windowInsetsPadding(WindowInsets.navigationBars)
                .padding(20.dp),
        ) {
            SaveButton(isPr || isFirstEver) {
                repo.saveSets(exerciseId, today, drafts.toList(), note)
                view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                onDone()
            }
        }

        if (isPr) {
            PrBurst(Modifier.align(Alignment.TopEnd).padding(top = 40.dp, end = 10.dp).size(110.dp))
        }

        if (confirmDelete) {
            AlertDialog(
                onDismissRequest = { confirmDelete = false },
                containerColor = Ink.surfaceHi,
                title = { Text("Remove ${ex.name}?", color = Ink.text, fontSize = 17.sp) },
                text = {
                    Text("Deletes all ${existing.size} sets logged for it today. " +
                         "The rest of today's workout and every other day are untouched.",
                        color = Ink.textDim, fontSize = 13.sp)
                },
                confirmButton = {
                    Surface(onClick = {
                        repo.deleteExerciseFromDay(exerciseId, today)
                        confirmDelete = false
                        onDone()
                    }, color = Ink.rose.copy(alpha = 0.18f), shape = RoundedCornerShape(12.dp)) {
                        Text("Remove", color = Ink.rose, fontWeight = FontWeight.Bold,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp))
                    }
                },
                dismissButton = {
                    Surface(onClick = { confirmDelete = false }, color = Color.Transparent,
                        shape = RoundedCornerShape(12.dp)) {
                        Text("Keep", color = Ink.textDim,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp))
                    }
                },
            )
        }

        AnimatedVisibility(
            visible = showHistory,
            enter = fadeIn(tween(180)) + slideInVertically(tween(260)) { it / 6 },
            exit = fadeOut(tween(140)) + slideOutVertically(tween(200)) { it / 6 },
        ) {
            ExerciseHistoryOverlay(repo, exerciseId) { showHistory = false }
        }
    }
}

/**
 * The chart for this exercise, over the top of the logging screen.
 *
 * It sits above rather than beside because the sets underneath are often half-entered, and the
 * whole point of glancing at history mid-workout is to decide the next number — which means coming
 * straight back to the row you were editing, with it intact.
 */
@Composable
private fun ExerciseHistoryOverlay(repo: Repo, exerciseId: Long, onClose: () -> Unit) {
    val exercise = remember(exerciseId) { repo.exercise(exerciseId) } ?: return
    Column(
        Modifier
            .fillMaxSize()
            .background(Ink.bg)
            .windowInsetsPadding(WindowInsets.statusBars)
            .padding(horizontal = 20.dp)
            .padding(top = 16.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Surface(onClick = onClose, color = Ink.surface, shape = CircleShape) {
                Icon(Icons.Rounded.ArrowBack, "back to logging", tint = Ink.textDim,
                    modifier = Modifier.padding(9.dp).size(20.dp))
            }
            Spacer(Modifier.width(14.dp))
            Caption("History")
        }
        Spacer(Modifier.height(16.dp))
        LazyColumn(
            Modifier.fillMaxSize(),
            contentPadding = PaddingValues(bottom = 40.dp),
        ) {
            item { ExerciseChartCard(repo, exercise, 0) }
            item {
                Spacer(Modifier.height(14.dp))
                Text("Back returns to your sets — nothing you have typed is lost.",
                    color = Ink.textFaint, fontSize = 11.sp)
            }
        }
    }
}

@Composable
private fun SetRow(
    index: Int,
    draft: SetDraft,
    prWeight: Double?,
    onChange: (SetDraft) -> Unit,
    onRemove: (() -> Unit)?,
) {
    val w = draft.weight.trim().replace(',', '.').toDoubleOrNull()
    val beatsPr = prWeight != null && w != null && w > prWeight
    val glow by animateColorAsState(
        if (beatsPr) Ink.gold.copy(alpha = 0.10f) else Color.Transparent, tween(400), label = "rowglow")

    Row(
        Modifier
            .fillMaxWidth()
            .background(Ink.surface, RoundedCornerShape(18.dp))
            .background(glow, RoundedCornerShape(18.dp))
            .padding(horizontal = 10.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier.size(28.dp).background(
                if (beatsPr) Ink.gold.copy(alpha = 0.2f) else Ink.surfaceHi, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Text("$index", color = if (beatsPr) Ink.gold else Ink.textDim,
                fontFamily = NumberFont, fontSize = 12.sp, fontWeight = FontWeight.Bold)
        }
        Spacer(Modifier.width(8.dp))
        Stepper(draft.reps, "reps", 1.0, 0) { onChange(draft.copy(reps = it)) }
        Spacer(Modifier.width(8.dp))
        // 2.5 kg steps: almost every logged weight is a multiple of it, because that is what the
        // plates and the machine stack actually offer.
        Stepper(draft.weight, "kg", 2.5, 1) { onChange(draft.copy(weight = it)) }
        if (onRemove != null) {
            Spacer(Modifier.width(4.dp))
            Surface(onClick = onRemove, color = Color.Transparent, shape = CircleShape) {
                Icon(Icons.Rounded.Close, "remove set", tint = Ink.textFaint,
                    modifier = Modifier.padding(6.dp).size(15.dp))
            }
        }
    }
}

/** A value with a minus and a plus either side. Typing is still allowed; tapping is the point. */
@Composable
private fun RowScope.Stepper(
    value: String,
    unit: String,
    step: Double,
    decimals: Int,
    onChange: (String) -> Unit,
) {
    val view = LocalView.current
    fun bump(by: Double) {
        val cur = value.trim().replace(',', '.').toDoubleOrNull() ?: 0.0
        val next = (cur + by).coerceAtLeast(0.0)
        onChange(if (decimals == 0) next.toInt().toString() else fmt(next))
        view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
    }
    Row(
        Modifier.weight(1f).background(Ink.surfaceHi, RoundedCornerShape(14.dp)),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        StepBtn(Icons.Rounded.Remove) { bump(-step) }
        Column(Modifier.weight(1f), horizontalAlignment = Alignment.CenterHorizontally) {
            BasicTextField(
                value = value,
                onValueChange = onChange,
                textStyle = TextStyle(color = Ink.text, fontSize = 17.sp,
                    fontFamily = NumberFont, fontWeight = FontWeight.Bold,
                    textAlign = TextAlign.Center),
                cursorBrush = SolidColor(Ink.accent),
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                decorationBox = { inner ->
                    Box(contentAlignment = Alignment.Center) {
                        if (value.isEmpty())
                            Text("–", color = Ink.textFaint, fontSize = 17.sp, fontFamily = NumberFont)
                        inner()
                    }
                },
                modifier = Modifier.fillMaxWidth(),
            )
            Text(unit, color = Ink.textFaint, fontSize = 8.5.sp)
        }
        StepBtn(Icons.Rounded.Add) { bump(step) }
    }
}

@Composable
private fun StepBtn(icon: androidx.compose.ui.graphics.vector.ImageVector, onClick: () -> Unit) {
    Surface(onClick = onClick, color = Color.Transparent, shape = CircleShape) {
        Icon(icon, null, tint = Ink.textDim, modifier = Modifier.padding(9.dp).size(16.dp))
    }
}

@Composable
private fun GhostButton(
    label: String,
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    Surface(onClick = onClick, color = Ink.surface, shape = RoundedCornerShape(16.dp), modifier = modifier) {
        Row(Modifier.padding(vertical = 13.dp), horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically) {
            Icon(icon, null, tint = Ink.textDim, modifier = Modifier.size(16.dp))
            Spacer(Modifier.width(7.dp))
            Text(label, color = Ink.textDim, fontSize = 13.sp)
        }
    }
}

@Composable
private fun SaveButton(celebrate: Boolean, onClick: () -> Unit) {
    val scale by animateFloatAsState(if (celebrate) 1.02f else 1f,
        spring(dampingRatio = 0.5f), label = "savescale")
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(20.dp),
        color = Color.Transparent,
        modifier = Modifier.fillMaxWidth().height(56.dp),
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(if (celebrate) goldBrush() else accentBrush(), RoundedCornerShape(20.dp)),
            contentAlignment = Alignment.Center,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(if (celebrate) Icons.Rounded.EmojiEvents else Icons.Rounded.Check, null,
                    tint = if (celebrate) Color(0xFF3A2A00) else Color.White,
                    modifier = Modifier.size(19.dp))
                Spacer(Modifier.width(9.dp))
                Text(if (celebrate) "Save that PR" else "Save",
                    color = if (celebrate) Color(0xFF3A2A00) else Color.White,
                    fontWeight = FontWeight.Bold, fontSize = 16.sp)
            }
        }
    }
}

/** Trim a trailing `.0` so 45.0 reads as 45 but 47.5 keeps its half. */
internal fun fmt(v: Double): String =
    if (v == v.toLong().toDouble()) v.toLong().toString() else String.format("%.1f", v)
