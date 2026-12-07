package dev.orbit.lift.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.Metrics
import dev.orbit.lift.data.Repo
import java.time.LocalDate
import java.time.temporal.ChronoUnit

/**
 * Pick any exercise, whether or not today's split mentions it.
 *
 * This is the screen that makes "Today is a suggestion" true rather than merely stated. Without it
 * a legs day that turned into triceps had nowhere to go, which was exactly the complaint — the plan
 * document promised any exercise was one tap away and the app did not provide the tap.
 *
 * Ordered by what is most likely wanted: the day's own muscle groups are not privileged, but
 * anything trained recently floats up, because the realistic case is swapping to something familiar
 * rather than discovering a new movement at 6 a.m.
 */
@Composable
fun PickerScreen(repo: Repo, today: LocalDate, onPick: (Long) -> Unit, onClose: () -> Unit) {
    val all = remember { repo.exercises() }
    val lastByEx = remember {
        all.associate { ex -> ex.id to repo.lastTime(ex.id, today.plusDays(1))?.day }
    }
    val prByEx = remember { all.associate { it.id to repo.prFor(it.id) } }

    var query by remember { mutableStateOf("") }
    var muscle by remember { mutableStateOf<String?>(null) }
    val muscles = remember(all) { all.map { it.muscle }.distinct() }

    val shown = remember(query, muscle, all) {
        all.filter { ex ->
            (muscle == null || ex.muscle == muscle) &&
            (query.isBlank() || ex.name.contains(query.trim(), ignoreCase = true) ||
                                ex.muscle.contains(query.trim(), ignoreCase = true))
        }.sortedWith(
            // Trained more recently first, never-trained last, then alphabetical.
            compareByDescending<dev.orbit.lift.data.Exercise> { lastByEx[it.id] ?: LocalDate.MIN }
                .thenBy { it.name })
    }

    Column(
        Modifier
            .fillMaxSize()
            .windowInsetsPadding(WindowInsets.statusBars)
            .padding(horizontal = 20.dp)
            .padding(top = 16.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Surface(onClick = onClose, color = Ink.surface, shape = CircleShape) {
                Icon(Icons.Rounded.ArrowBack, "back", tint = Ink.textDim,
                    modifier = Modifier.padding(9.dp).size(20.dp))
            }
            Spacer(Modifier.width(14.dp))
            Text("Add exercise", color = Ink.text, fontSize = 22.sp, fontWeight = FontWeight.Bold)
        }

        Spacer(Modifier.height(16.dp))

        Row(
            Modifier.fillMaxWidth().background(Ink.surface, RoundedCornerShape(16.dp))
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(Icons.Rounded.Search, null, tint = Ink.textFaint, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(10.dp))
            BasicTextField(
                value = query, onValueChange = { query = it },
                textStyle = TextStyle(color = Ink.text, fontSize = 15.sp),
                cursorBrush = SolidColor(Ink.accent), singleLine = true,
                decorationBox = { inner ->
                    Box {
                        if (query.isEmpty())
                            Text("search 49 exercises…", color = Ink.textFaint, fontSize = 15.sp)
                        inner()
                    }
                },
                modifier = Modifier.weight(1f),
            )
            if (query.isNotEmpty()) {
                Surface(onClick = { query = "" }, color = Color.Transparent, shape = CircleShape) {
                    Icon(Icons.Rounded.Close, "clear", tint = Ink.textFaint,
                        modifier = Modifier.padding(3.dp).size(16.dp))
                }
            }
        }

        Spacer(Modifier.height(12.dp))
        Row(Modifier.horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            PickChip("All", muscle == null) { muscle = null }
            muscles.forEach { m -> PickChip(m, muscle == m) { muscle = m } }
        }

        Spacer(Modifier.height(12.dp))

        LazyColumn(
            Modifier.fillMaxSize(),
            contentPadding = PaddingValues(bottom = 40.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(shown, key = { it.id }) { ex ->
                val last = lastByEx[ex.id]
                val pr = prByEx[ex.id]
                Surface(
                    onClick = { onPick(ex.id) },
                    color = Ink.surface,
                    shape = RoundedCornerShape(16.dp),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Row(Modifier.padding(15.dp), verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(ex.name, color = Ink.text, fontSize = 15.sp,
                                fontWeight = FontWeight.Medium)
                            Spacer(Modifier.height(3.dp))
                            Row {
                                Text(ex.muscle.uppercase(), color = Ink.textFaint,
                                    fontSize = 9.sp, letterSpacing = 1.sp)
                                if (last != null) {
                                    val d = ChronoUnit.DAYS.between(last, today)
                                    Text("  ·  ${if (d == 0L) "today" else "${d}d ago"}",
                                        color = Ink.textDim, fontSize = 11.sp)
                                }
                                pr?.let {
                                    Text("  ·  PR ${fmt(Metrics.oneDp(it))}",
                                        color = Ink.gold.copy(alpha = 0.7f), fontSize = 11.sp)
                                }
                            }
                        }
                        Text("+", color = Ink.accent, fontSize = 22.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
            if (shown.isEmpty()) {
                item {
                    Text("nothing matches \"$query\"", color = Ink.textFaint, fontSize = 13.sp,
                        modifier = Modifier.padding(20.dp))
                }
            }
        }
    }
}

@Composable
private fun PickChip(label: String, on: Boolean, onClick: () -> Unit) {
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
