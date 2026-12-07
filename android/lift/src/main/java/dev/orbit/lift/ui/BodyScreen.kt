package dev.orbit.lift.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.*
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.data.Repo
import dev.orbit.lift.data.Sync
import androidx.compose.material.icons.rounded.CloudUpload
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.platform.LocalContext
import java.time.LocalDate
import java.time.format.DateTimeFormatter

/**
 * Body weight, and the whole-history numbers.
 *
 * Four entries in nine months set the tone here: this is prompted every ten days at most and is
 * never allowed to become a chore. One number, one tap, gone.
 */
@Composable
fun BodyScreen(repo: Repo, today: LocalDate, revision: Int, onSaved: () -> Unit) {
    val entries = remember(revision) { repo.bodyweights() }
    val stats = remember(revision) { repo.stats(today) }
    val due = remember(revision) { repo.bodyweightDue(today) }
    var kg by remember(revision) { mutableStateOf(entries.lastOrNull()?.second?.let(::fmt) ?: "") }
    val fmtD = remember { DateTimeFormatter.ofPattern("d MMM yyyy") }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .windowInsetsPadding(WindowInsets.statusBars)
            .padding(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 150.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Text("Body", color = Ink.text, fontSize = 30.sp, fontWeight = FontWeight.Bold)

        if (due) {
            Panel(Modifier.fillMaxWidth(), tint = Color(0xFF161A24)) {
                Column(Modifier.padding(16.dp)) {
                    Text("Weigh in?", color = Ink.text, fontWeight = FontWeight.Bold, fontSize = 15.sp)
                    Text("It has been a while. One number, then it will not ask again for ten days.",
                        color = Ink.textDim, fontSize = 12.sp)
                    Spacer(Modifier.height(6.dp))
                    Surface(
                        onClick = { repo.snoozeBodyweight(today); onSaved() },
                        color = Color.Transparent,
                        shape = RoundedCornerShape(10.dp),
                    ) {
                        Text("Not now", color = Ink.accent, fontSize = 12.sp,
                            modifier = Modifier.padding(horizontal = 4.dp, vertical = 6.dp))
                    }
                }
            }
        }

        Panel(Modifier.fillMaxWidth(), radius = 24) {
            Column(Modifier.padding(18.dp)) {
                Caption("Latest")
                Spacer(Modifier.height(6.dp))
                Row(verticalAlignment = Alignment.Bottom) {
                    AnimatedNumber(entries.lastOrNull()?.second ?: 0.0, suffix = " kg",
                        color = Ink.text, size = 40)
                }
                entries.lastOrNull()?.let {
                    Text("on ${it.first.format(fmtD)}", color = Ink.textFaint, fontSize = 11.sp)
                }
                if (entries.size >= 2) {
                    Spacer(Modifier.height(16.dp))
                    WeightChart(entries.map { it.second }, Modifier.fillMaxWidth().height(110.dp))
                }
            }
        }

        Panel(Modifier.fillMaxWidth(), radius = 20) {
            Column(Modifier.padding(16.dp)) {
                Caption("Log today")
                Spacer(Modifier.height(10.dp))
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Row(
                        Modifier.weight(1f).background(Ink.surfaceHi, RoundedCornerShape(14.dp)),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Surface(onClick = {
                            kg = fmt(((kg.toDoubleOrNull() ?: 0.0) - 0.1).coerceAtLeast(0.0))
                        }, color = Color.Transparent, shape = RoundedCornerShape(14.dp)) {
                            Icon(Icons.Rounded.Remove, null, tint = Ink.textDim,
                                modifier = Modifier.padding(11.dp).size(16.dp))
                        }
                        BasicTextField(
                            value = kg, onValueChange = { kg = it },
                            textStyle = TextStyle(color = Ink.text, fontSize = 18.sp,
                                fontFamily = NumberFont, fontWeight = FontWeight.Bold,
                                textAlign = TextAlign.Center),
                            cursorBrush = SolidColor(Ink.accent), singleLine = true,
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                            modifier = Modifier.weight(1f),
                        )
                        Surface(onClick = {
                            kg = fmt((kg.toDoubleOrNull() ?: 0.0) + 0.1)
                        }, color = Color.Transparent, shape = RoundedCornerShape(14.dp)) {
                            Icon(Icons.Rounded.Add, null, tint = Ink.textDim,
                                modifier = Modifier.padding(11.dp).size(16.dp))
                        }
                    }
                    Spacer(Modifier.width(12.dp))
                    Surface(
                        onClick = {
                            kg.trim().replace(',', '.').toDoubleOrNull()?.let {
                                if (it > 0) { repo.saveBodyweight(today, it); onSaved() }
                            }
                        },
                        color = Color.Transparent, shape = RoundedCornerShape(16.dp),
                    ) {
                        Box(Modifier.background(accentBrush(), RoundedCornerShape(16.dp))
                            .padding(horizontal = 22.dp, vertical = 14.dp)) {
                            Text("Save", color = Color.White, fontWeight = FontWeight.Bold, fontSize = 14.sp)
                        }
                    }
                }
            }
        }

        SyncCard(repo, revision, onSaved)

        Caption("All time")
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Stat("SESSIONS", "${stats.totalSessions}", Modifier.weight(1f))
            Stat("SETS", "${stats.totalSets}", Modifier.weight(1f))
            Stat("TONNAGE", "${(stats.totalVolumeKg / 1000).toInt()}t", Modifier.weight(1f))
        }
    }
}

/**
 * Push the log to the hub.
 *
 * One button, and a status line that says what actually happened. Sync is not allowed to be the
 * reason a set does not get logged, so it runs off the main thread, every failure is a string
 * rather than a thrown exception, and nothing here blocks the rest of the screen.
 */
@Composable
private fun SyncCard(repo: Repo, revision: Int, onSaved: () -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var busy by remember { mutableStateOf(false) }
    var status by remember(revision) { mutableStateOf<String?>(null) }
    val last = remember(revision, status) { Sync.lastSync(repo) }
    val local = remember { Sync.onLocalNetwork(ctx) }

    Panel(Modifier.fillMaxWidth(), radius = 20) {
        Row(Modifier.padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Rounded.CloudUpload, null,
                tint = if (local) Ink.accent else Ink.textFaint, modifier = Modifier.size(20.dp))
            Spacer(Modifier.width(13.dp))
            Column(Modifier.weight(1f)) {
                Text("Send to hub", color = Ink.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                Text(
                    status
                        ?: last?.let { "last sent $it" }
                        ?: if (local) "not sent yet" else "join Wi-Fi to send",
                    color = Ink.textFaint, fontSize = 11.sp)
            }
            Spacer(Modifier.width(10.dp))
            Surface(
                onClick = {
                    if (busy) return@Surface
                    busy = true; status = "sending…"
                    scope.launch {
                        val r = withContext(Dispatchers.IO) { Sync.push(ctx, repo) }
                        status = r; busy = false; onSaved()
                    }
                },
                color = Ink.accent.copy(alpha = 0.16f),
                shape = RoundedCornerShape(14.dp),
            ) {
                Text(if (busy) "…" else "Send", color = Ink.accent, fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(horizontal = 18.dp, vertical = 10.dp))
            }
        }
    }
}

@Composable
private fun Stat(label: String, value: String, modifier: Modifier = Modifier) {
    Panel(modifier, radius = 18) {
        Column(Modifier.padding(14.dp)) {
            Text(value, color = Ink.text, fontFamily = NumberFont,
                fontWeight = FontWeight.Bold, fontSize = 19.sp)
            Text(label, color = Ink.textFaint, fontSize = 9.sp, letterSpacing = 0.8.sp)
        }
    }
}

@Composable
private fun WeightChart(values: List<Double>, modifier: Modifier = Modifier) {
    Canvas(modifier) {
        if (values.size < 2) return@Canvas
        val lo = values.min().toFloat(); val hi = values.max().toFloat()
        val span = (hi - lo).takeIf { it > 0.01f } ?: 1f
        val pad = 10.dp.toPx()
        val w = size.width - pad * 2; val h = size.height - pad * 2
        val p = Path(); val fill = Path()
        values.forEachIndexed { i, v ->
            val x = pad + w * i / (values.size - 1f)
            val y = pad + h - h * ((v.toFloat() - lo) / span) * 0.8f - h * 0.1f
            if (i == 0) { p.moveTo(x, y); fill.moveTo(x, size.height); fill.lineTo(x, y) }
            else { p.lineTo(x, y); fill.lineTo(x, y) }
        }
        fill.lineTo(pad + w, size.height); fill.close()
        drawPath(fill, Brush.verticalGradient(
            listOf(Ink.mint.copy(alpha = 0.22f), Color.Transparent)))
        drawPath(p, Ink.mint, style = Stroke(2.4.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
        val lastX = pad + w
        val lastY = pad + h - h * ((values.last().toFloat() - lo) / span) * 0.8f - h * 0.1f
        drawCircle(Ink.mint, 4.dp.toPx(), Offset(lastX, lastY))
    }
}
