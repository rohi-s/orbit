package com.rohit.roomcontrol.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.rohit.roomcontrol.*

private val PRESETS = listOf("Every day" to 127, "Weekdays" to 62, "Weekend" to 65)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ScheduleCard(
    alarm: Alarm,
    dirty: Boolean,
    deviceMinute: Int,
    deviceDow: Int,
    staggerDs: Int,
    onEdit: (Alarm) -> Unit,
    onSave: () -> Unit,
    onDelete: () -> Unit,
    expandInitially: Boolean = false
) {
    var showPicker by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }

    Card(
        modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
        border = if (dirty) BorderStroke(1.dp, MaterialTheme.colorScheme.tertiary) else null
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {

            // ---- time + enable ------------------------------------------------
            Row(verticalAlignment = Alignment.CenterVertically) {
                Switch(
                    checked = alarm.en == 1,
                    onCheckedChange = { onEdit(alarm.copy(en = if (it) 1 else 0)) }
                )
                Spacer(Modifier.width(12.dp))
                // 24-hour, always — no locale involved, unlike the browser input.
                Text(
                    "%02d:%02d".format(alarm.h, alarm.m),
                    style = MaterialTheme.typography.headlineSmall,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.clickable { showPicker = true }
                )
                Spacer(Modifier.weight(1f))
                IconButton(onClick = { confirmDelete = true }) {
                    Icon(Icons.Default.Delete, "Delete", tint = MaterialTheme.colorScheme.error)
                }
            }

            TextButton(onClick = { showPicker = true }, contentPadding = PaddingValues(0.dp)) {
                Text("Change time", style = MaterialTheme.typography.labelMedium)
            }

            // ---- action chain -------------------------------------------------
            alarm.a.forEachIndexed { index, action ->
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    ActionDropdown(
                        value = action,
                        modifier = Modifier.weight(1f)
                    ) { picked ->
                        val next = alarm.a.toMutableList().also { it[index] = picked }
                        onEdit(alarm.copy(a = next))
                    }
                    if (alarm.a.size > 1) {
                        IconButton(onClick = {
                            val next = alarm.a.toMutableList().also { it.removeAt(index) }
                            onEdit(alarm.copy(a = next))
                        }) { Icon(Icons.Default.Close, "Remove action") }
                    }
                }
            }

            if (alarm.a.size < MAX_ACTIONS) {
                OutlinedButton(
                    onClick = { onEdit(alarm.copy(a = alarm.a + 0)) },
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Icon(Icons.Default.Add, null, Modifier.size(16.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Add another action", style = MaterialTheme.typography.labelMedium)
                }
            }

            if (alarm.a.size > 1) {
                Text(
                    "Runs in order, ${"%.1f".format(staggerDs / 10f)}s apart",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }

            // ---- repeat presets ----------------------------------------------
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.fillMaxWidth()) {
                PRESETS.forEach { (label, mask) ->
                    FilterChip(
                        selected = alarm.d == mask,
                        onClick = { onEdit(alarm.copy(d = if (alarm.d == mask) 0 else mask)) },
                        label = { Text(label, style = MaterialTheme.typography.labelSmall, maxLines = 1) },
                        modifier = Modifier.weight(1f)
                    )
                }
            }

            // ---- day chips ----------------------------------------------------
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp), modifier = Modifier.fillMaxWidth()) {
                DAY_LABELS.forEachIndexed { i, label ->
                    val on = alarm.d and (1 shl i) != 0
                    FilterChip(
                        selected = on,
                        onClick = {
                            val mask = if (on) alarm.d and (1 shl i).inv() else alarm.d or (1 shl i)
                            onEdit(alarm.copy(d = mask))
                        },
                        label = { Text(label, style = MaterialTheme.typography.labelSmall) },
                        modifier = Modifier.weight(1f)
                    )
                }
            }

            // ---- one-time + save ---------------------------------------------
            Row(verticalAlignment = Alignment.CenterVertically) {
                Checkbox(
                    checked = alarm.ot == 1,
                    onCheckedChange = { onEdit(alarm.copy(ot = if (it) 1 else 0)) }
                )
                Text("One-time", style = MaterialTheme.typography.bodySmall)
                Spacer(Modifier.weight(1f))
                Button(onClick = onSave, enabled = dirty) {
                    Text(if (dirty) "Save" else "Saved")
                }
            }

            HorizontalDivider()

            Row {
                Text(
                    summary(alarm),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.weight(1f)
                )
                nextFire(alarm, deviceMinute, deviceDow)?.let {
                    Text(
                        it,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.primary,
                        fontWeight = FontWeight.SemiBold
                    )
                }
            }
        }
    }

    if (showPicker) {
        val state = rememberTimePickerState(
            initialHour = alarm.h,
            initialMinute = alarm.m,
            is24Hour = true          // forced, regardless of device locale
        )
        AlertDialog(
            onDismissRequest = { showPicker = false },
            title = { Text("Set time (24h)") },
            text = { TimePicker(state = state) },
            confirmButton = {
                TextButton(onClick = {
                    onEdit(alarm.copy(h = state.hour, m = state.minute))
                    showPicker = false
                }) { Text("OK") }
            },
            dismissButton = { TextButton(onClick = { showPicker = false }) { Text("Cancel") } }
        )
    }

    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete schedule?") },
            text = { Text(summary(alarm)) },
            confirmButton = {
                TextButton(onClick = { confirmDelete = false; onDelete() }) {
                    Text("Delete", color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Cancel") } }
        )
    }
}

/**
 * Grouped picker rather than a 27-entry dropdown. Opens a dialog with the actions
 * split by category, matching the console's optgroups.
 */
@Composable
private fun ActionDropdown(value: Int, modifier: Modifier = Modifier, onPick: (Int) -> Unit) {
    var open by remember { mutableStateOf(false) }

    OutlinedButton(
        onClick = { open = true },
        modifier = modifier,
        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
    ) {
        Text(
            ACTIONS.getOrElse(value) { "Action $value" },
            style = MaterialTheme.typography.bodyMedium,
            maxLines = 1,
            modifier = Modifier.weight(1f)
        )
        Icon(Icons.Default.ArrowDropDown, contentDescription = null)
    }

    if (open) {
        AlertDialog(
            onDismissRequest = { open = false },
            title = { Text("Action") },
            text = {
                LazyColumn(Modifier.heightIn(max = 420.dp)) {
                    ACTION_GROUPS.forEach { (group, ids) ->
                        item {
                            Text(
                                group.uppercase(),
                                style = MaterialTheme.typography.labelSmall,
                                fontWeight = FontWeight.SemiBold,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                modifier = Modifier.padding(top = 14.dp, bottom = 4.dp)
                            )
                        }
                        items(ids) { id ->
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .clickable { onPick(id); open = false }
                                    .padding(vertical = 12.dp, horizontal = 4.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Text(
                                    ACTIONS[id],
                                    Modifier.weight(1f),
                                    style = MaterialTheme.typography.bodyMedium
                                )
                                if (id == value) {
                                    Icon(Icons.Default.Check, null, tint = MaterialTheme.colorScheme.primary)
                                }
                            }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { open = false }) { Text("Close") } }
        )
    }
}

private fun summary(a: Alarm): String {
    if (a.en == 0) return "Disabled"
    val at = " at %02d:%02d".format(a.h, a.m)
    if (a.ot == 1) return "Once$at, then self-disables"
    if (a.d == 0) return "No days selected — will not run"
    PRESETS.firstOrNull { it.second == a.d }?.let { return it.first + at }
    val days = (0..6).filter { a.d and (1 shl it) != 0 }.map { DAY_NAMES[it] }
    return days.joinToString(", ") + at
}

private fun nextFire(a: Alarm, nowMin: Int, dow: Int): String? {
    if (a.en == 0 || nowMin < 0 || dow < 0) return null
    val slot = a.minuteOfDay
    if (a.ot == 1) {
        var d = slot - nowMin
        if (d < 0) d += 1440
        return "in " + humanise(d)
    }
    if (a.d == 0) return null
    for (k in 0..7) {
        val day = (dow + k) % 7
        if (a.d and (1 shl day) == 0) continue
        val d = k * 1440 + slot - nowMin
        if (d >= 0) return "in " + humanise(d)
    }
    return null
}

private fun humanise(mins: Int): String {
    if (mins < 1) return "moments"
    val d = mins / 1440
    val h = (mins % 1440) / 60
    val m = mins % 60
    return when {
        d > 0 -> "${d}d ${h}h"
        h > 0 -> "${h}h ${m}m"
        else -> "${m}m"
    }
}

@Composable
fun StaggerRow(staggerDs: Int, onSet: (Int) -> Unit) {
    val options = listOf(5 to "0.5s", 10 to "1s", 15 to "1.5s", 20 to "2s", 30 to "3s", 50 to "5s")
    Column(Modifier.padding(top = 10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            "Gap between chained actions",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        Row(horizontalArrangement = Arrangement.spacedBy(4.dp), modifier = Modifier.fillMaxWidth()) {
            options.forEach { (ds, label) ->
                FilterChip(
                    selected = staggerDs == ds,
                    onClick = { onSet(ds) },
                    label = { Text(label, style = MaterialTheme.typography.labelSmall, maxLines = 1) },
                    modifier = Modifier.weight(1f)
                )
            }
        }
    }
}
