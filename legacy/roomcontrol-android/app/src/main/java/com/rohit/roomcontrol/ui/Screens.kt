package com.rohit.roomcontrol.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.rohit.roomcontrol.*

private val EDGE = 14.dp

@Composable
private fun ScreenScaffold(content: @Composable ColumnScope.() -> Unit) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = EDGE),
        verticalArrangement = Arrangement.spacedBy(6.dp),
        content = {
            content()
            // Enough room to scroll every control clear of the floating action button.
            Spacer(Modifier.height(130.dp))
        }
    )
}

// ---------------------------------------------------------------- Room

@Composable
fun RoomScreen(vm: RoomViewModel) {
    ScreenScaffold {
        SectionLabel("Lights & Fan")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            BigButton("Main Light", Modifier.weight(1f)) { vm.toggleRelay(1, "Main light") }
            BigButton("Night Light", Modifier.weight(1f)) { vm.toggleRelay(2, "Night light") }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            BigButton("Fan Power", Modifier.weight(1f)) { vm.toggleRelay(3, "Fan power") }
            BigButton("Wake PC", Modifier.weight(1f), accent = true) { vm.wakePc() }
        }

        SectionLabel("Fan Speed")
        SegmentedSpeed { vm.fanSpeed(it) }

        SectionLabel("Scenes")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            SmallButton("Dim All", Modifier.weight(1f)) { vm.dim(0) }
            SmallButton("Dim Lights", Modifier.weight(1f)) { vm.dim(1) }
            SmallButton("Undim", Modifier.weight(1f)) { vm.dim(2) }
        }
    }
}

// ---------------------------------------------------------------- AC

@Composable
fun AcScreen(vm: RoomViewModel) {
    // Grouped by function instead of a flat 12-button grid - the remote's own
    // layout, which is far easier to hit without reading every label.
    ScreenScaffold {
        SectionLabel("Power")
        BigButton("Power", Modifier.fillMaxWidth(), accent = true) { vm.acButton(0) }

        SectionLabel("Mode")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            SmallButton("Cool", Modifier.weight(1f)) { vm.acButton(6) }
            SmallButton("Dry", Modifier.weight(1f)) { vm.acButton(7) }
            SmallButton("Fan", Modifier.weight(1f)) { vm.acButton(8) }
        }

        SectionLabel("Temperature")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            BigButton("Temp  −", Modifier.weight(1f)) { vm.acButton(4) }
            BigButton("Temp  +", Modifier.weight(1f)) { vm.acButton(3) }
        }

        SectionLabel("Airflow")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            SmallButton("Fan Speed", Modifier.weight(1f)) { vm.acButton(9) }
            SmallButton("Sweep", Modifier.weight(1f)) { vm.acButton(1) }
            SmallButton("Turbo", Modifier.weight(1f)) { vm.acButton(2) }
        }

        SectionLabel("Other")
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            SmallButton("Timer", Modifier.weight(1f)) { vm.acButton(5) }
            SmallButton("Sleep", Modifier.weight(1f)) { vm.acButton(10) }
            SmallButton("Eco", Modifier.weight(1f)) { vm.acButton(11) }
        }

        Spacer(Modifier.height(6.dp))
        Text(
            "Sent as IR through the Arduino. Each press advances the remote's rolling " +
                "code, matching the real handset.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
        )
    }
}

// ---------------------------------------------------------------- Schedules

@Composable
fun SchedulesScreen(vm: RoomViewModel, ui: UiState, justAdded: Int?) {
    ScreenScaffold {
        if (ui.visibleAlarms.isEmpty()) {
            Spacer(Modifier.height(20.dp))
            Text(
                "No schedules yet.",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold
            )
            Text(
                "Tap Add to create one. Each schedule can chain up to $MAX_ACTIONS actions.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant
            )
        }

        ui.visibleAlarms.forEach { alarm ->
            ScheduleCard(
                alarm = alarm,
                dirty = alarm.id in ui.dirty,
                deviceMinute = ui.status?.min ?: -1,
                deviceDow = ui.status?.dow ?: -1,
                staggerDs = ui.status?.stag ?: 15,
                onEdit = vm::editAlarm,
                onSave = { vm.saveAlarm(alarm.id) },
                onDelete = { vm.deleteAlarm(alarm.id) },
                expandInitially = justAdded == alarm.id
            )
        }

        if (ui.visibleAlarms.isNotEmpty()) {
            HorizontalDivider(Modifier.padding(vertical = 10.dp))
            StaggerRow(ui.status?.stag ?: 15) { vm.setStagger(it) }
            Spacer(Modifier.height(10.dp))
            OutlinedButton(onClick = { vm.clearAllAlarms() }, modifier = Modifier.fillMaxWidth()) {
                Icon(Icons.Default.Delete, null, Modifier.size(18.dp))
                Spacer(Modifier.width(6.dp))
                Text("Clear All Schedules")
            }
        }
    }
}

// ---------------------------------------------------------------- Status

@Composable
fun StatusScreen(vm: RoomViewModel, ui: UiState) {
    val s = ui.status
    ScreenScaffold {
        SectionLabel("Device")
        if (s == null) {
            Text(
                if (ui.online) "Loading…" else "Cannot reach ${ui.host}\n${ui.error ?: ""}",
                style = MaterialTheme.typography.bodyMedium,
                color = if (ui.online) MaterialTheme.colorScheme.onSurfaceVariant
                        else MaterialTheme.colorScheme.error
            )
        } else {
            StatCard(
                listOf(
                    "Clock" to (s.t + if (s.sync == 1) "  (NTP locked)" else "  (not synced)"),
                    "Address" to s.ip,
                    "Uptime" to formatUptime(s.up),
                    "Free heap" to "%.1f kB".format(s.heap / 1024f),
                    "WiFi signal" to "${s.rssi} dBm",
                    "Action queue" to if (s.q == 0) "idle" else "${s.q} pending",
                    "Boot count" to "#${s.boots}",
                    "Last reset" to s.rst
                )
            )

            // Only genuinely unexplained resets. "Software/System restart" is what a
            // normal OTA flash or ESP.restart() produces, so flagging it would cry wolf.
            val odd = listOf("Exception", "Watchdog", "Unknown").any { s.rst.contains(it, ignoreCase = true) }
            if (odd) {
                Spacer(Modifier.height(8.dp))
                Surface(
                    color = MaterialTheme.colorScheme.errorContainer,
                    shape = MaterialTheme.shapes.medium
                ) {
                    Text(
                        "Last reset was \"${s.rst}\". A climbing boot count with this reason " +
                            "means the ESP is rebooting on its own — worth watching.",
                        modifier = Modifier.padding(12.dp),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onErrorContainer
                    )
                }
            }
        }

        SectionLabel("Activity")
        Text(
            "Every command the device acts on, tagged by source. Nothing here during a " +
                "stray relay flip means it came from the Arduino side.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant
        )
        Spacer(Modifier.height(4.dp))
        ActivityLog(s?.log ?: emptyList())
    }
}

@Composable
private fun StatCard(rows: List<Pair<String, String>>) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(vertical = 4.dp)) {
            rows.forEachIndexed { i, (k, v) ->
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 9.dp)
                ) {
                    Text(
                        k,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f)
                    )
                    Text(v, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
                }
                if (i < rows.lastIndex) HorizontalDivider(Modifier.padding(horizontal = 14.dp))
            }
        }
    }
}

@Composable
fun ActivityLog(log: List<LogEvent>) {
    Surface(
        color = MaterialTheme.colorScheme.surface,
        shape = MaterialTheme.shapes.medium,
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline.copy(alpha = 0.4f)),
        modifier = Modifier.fillMaxWidth()
    ) {
        Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            if (log.isEmpty()) {
                Text(
                    "No events recorded yet.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
            log.forEach { e ->
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        e.t,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.width(44.dp)
                    )
                    Text(
                        e.s,
                        style = MaterialTheme.typography.bodySmall,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.width(46.dp)
                    )
                    Text(e.m, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
                }
            }
        }
    }
}
