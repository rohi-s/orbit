package com.rohit.roomcontrol.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.background
import com.rohit.roomcontrol.AC_BUTTONS
import com.rohit.roomcontrol.UiState

@Composable
fun SectionLabel(text: String) {
    Text(
        text.uppercase(),
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.SemiBold,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(top = 16.dp, bottom = 2.dp)
    )
}

@Composable
fun BigButton(label: String, modifier: Modifier = Modifier, accent: Boolean = false, onClick: () -> Unit) {
    if (accent) {
        Button(onClick = onClick, modifier = modifier.height(60.dp)) {
            Text(label, textAlign = TextAlign.Center)
        }
    } else {
        FilledTonalButton(onClick = onClick, modifier = modifier.height(60.dp)) {
            Text(label, textAlign = TextAlign.Center)
        }
    }
}

@Composable
fun SmallButton(label: String, modifier: Modifier = Modifier, onClick: () -> Unit) {
    OutlinedButton(onClick = onClick, modifier = modifier.height(46.dp), contentPadding = PaddingValues(4.dp)) {
        Text(label, style = MaterialTheme.typography.labelLarge, textAlign = TextAlign.Center, maxLines = 1)
    }
}

@Composable
fun SegmentedSpeed(onPick: (Int) -> Unit) {
    val labels = listOf("Off", "1", "2", "3", "4")
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.fillMaxWidth()) {
        labels.forEachIndexed { i, l ->
            OutlinedButton(
                onClick = { onPick(i) },
                modifier = Modifier.weight(1f).height(46.dp),
                contentPadding = PaddingValues(2.dp)
            ) { Text(l, maxLines = 1) }
        }
    }
}

@Composable
fun AcGrid(onPick: (Int) -> Unit) {
    // 12 buttons in rows of 3, laid out manually so the whole screen stays a
    // single scrollable Column (nested LazyGrid inside scroll is a crash).
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        AC_BUTTONS.chunked(3).forEachIndexed { row, chunk ->
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.fillMaxWidth()) {
                chunk.forEachIndexed { col, name ->
                    val index = row * 3 + col
                    SmallButton(name, Modifier.weight(1f)) { onPick(index) }
                }
                // keep the last row aligned if it is short
                repeat(3 - chunk.size) { Spacer(Modifier.weight(1f)) }
            }
        }
    }
}

@Composable
fun StatusStrip(ui: UiState) {
    val s = ui.status
    Column(verticalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.padding(top = 6.dp)) {
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
            Chip(
                text = s?.t ?: "--:--",
                bold = true,
                leading = { Dot(if (s?.sync == 1) Color(0xFF22C55E) else Color(0xFFEF4444)) }
            )
            if (!ui.online) Chip("offline", warn = true)
            s?.let { Chip("up ${formatUptime(it.up)}") }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            s?.let {
                Chip("heap ${"%.1f".format(it.heap / 1024f)}k")
                Chip("${it.rssi} dBm")
                if (it.q > 0) Chip("queued ${it.q}", warn = true)
            }
        }
        s?.let {
            val odd = it.rst.isNotEmpty() && !it.rst.contains("Power") && !it.rst.contains("External")
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Chip("boot #${it.boots}  ${it.rst}", warn = odd)
            }
        }
        if (ui.error != null && !ui.online) {
            Text(
                "Cannot reach ${ui.host} — ${ui.error}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error
            )
        }
    }
}

@Composable
private fun Dot(color: Color) {
    Box(Modifier.size(7.dp).clip(CircleShape).background(color))
}

@Composable
fun Chip(text: String, bold: Boolean = false, warn: Boolean = false, leading: @Composable (() -> Unit)? = null) {
    val border = if (warn) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.outline.copy(alpha = 0.5f)
    Surface(
        shape = CircleShape,
        color = MaterialTheme.colorScheme.surface,
        border = BorderStroke(1.dp, border)
    ) {
        Row(
            Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp)
        ) {
            leading?.invoke()
            Text(
                text,
                style = MaterialTheme.typography.labelSmall,
                fontWeight = if (bold) FontWeight.Bold else FontWeight.Normal,
                fontFamily = if (bold) FontFamily.Monospace else FontFamily.Default,
                color = if (warn) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
            )
        }
    }
}

fun formatUptime(seconds: Long): String {
    val d = seconds / 86400
    val h = (seconds % 86400) / 3600
    val m = (seconds % 3600) / 60
    return when {
        d > 0 -> "${d}d ${h}h"
        h > 0 -> "${h}h ${m}m"
        else -> "${m}m"
    }
}
