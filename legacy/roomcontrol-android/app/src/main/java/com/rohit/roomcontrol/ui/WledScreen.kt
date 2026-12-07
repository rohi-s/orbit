package com.rohit.roomcontrol.ui

import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Colorize
import androidx.compose.material.icons.filled.OpenInNew
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.rohit.roomcontrol.*

private const val WLED_APP_PKG = "ca.cgagnier.wlednativeandroid"

@Composable
fun WledScreen(vm: WledViewModel, ui: WledUi) {
    val ctx = LocalContext.current
    // Resolved once. Requires the <queries> entry in the manifest, otherwise Android
    // 11+ reports every other package as absent.
    val wledAppInstalled = remember {
        ctx.packageManager.getLaunchIntentForPackage(WLED_APP_PKG) != null
    }
    var pickEffect by remember { mutableStateOf(false) }
    var pickPalette by remember { mutableStateOf(false) }
    var showPicker by remember { mutableStateOf(false) }

    val st = ui.state
    val seg = st?.seg0

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 14.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        if (st == null) {
            Spacer(Modifier.height(24.dp))
            Text(
                if (ui.failures == 0) "Connecting…" else "Cannot reach WLED at ${ui.host}",
                style = MaterialTheme.typography.bodyMedium,
                color = if (ui.failures == 0) MaterialTheme.colorScheme.onSurfaceVariant
                        else MaterialTheme.colorScheme.error
            )
            ui.error?.let {
                Spacer(Modifier.height(6.dp))
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
            }
        } else {
            LiveOverrideBanner(ui, st) { vm.setLiveOverride(it) }

            // ---- power + brightness -------------------------------------
            Card(Modifier.fillMaxWidth().padding(top = 8.dp)) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        val (r, g, b) = st.primary
                        Box(
                            Modifier
                                .size(38.dp)
                                .clip(CircleShape)
                                .background(if (st.on) Color(r, g, b) else MaterialTheme.colorScheme.surfaceVariant)
                                .border(1.dp, MaterialTheme.colorScheme.outline.copy(alpha = 0.5f), CircleShape)
                        )
                        Spacer(Modifier.width(14.dp))
                        Column(Modifier.weight(1f)) {
                            Text(
                                ui.info?.name ?: "WLED",
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold
                            )
                            Text(
                                "${ui.info?.leds?.count ?: 0} LEDs · ${if (st.on) "on" else "off"}",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                        Switch(checked = st.on, onCheckedChange = { vm.togglePower() })
                    }

                    Spacer(Modifier.height(4.dp))
                    LabelledSlider(
                        label = "Brightness",
                        value = st.bri,
                        range = 1f..255f,
                        onCommit = vm::setBrightness
                    )
                }
            }

            // ---- colours --------------------------------------------------
            SectionLabel("Colour")
            SwatchRow(
                current = st.primary,
                onPick = { name, rgb -> vm.setColor(name, rgb) },
                onCustom = { showPicker = true }
            )

            // ---- effect + palette ----------------------------------------
            SectionLabel("Effect & Palette")
            PickerRow(
                label = "Effect",
                value = ui.effects.getOrElse(seg?.fx ?: 0) { "…" },
                onClick = { if (ui.effects.isNotEmpty()) pickEffect = true }
            )
            PickerRow(
                label = "Palette",
                value = ui.palettes.getOrElse(seg?.pal ?: 0) { "…" },
                onClick = { if (ui.palettes.isNotEmpty()) pickPalette = true }
            )

            Spacer(Modifier.height(6.dp))
            LabelledSlider("Speed", seg?.sx ?: 128, 0f..255f, vm::setSpeed)
            LabelledSlider("Intensity", seg?.ix ?: 128, 0f..255f, vm::setIntensity)
        }

        // ---- launch the dedicated app -----------------------------------
        // Only offered when the app is actually present; no Play Store upsell for
        // something that isn't installed.
        if (wledAppInstalled) {
            Spacer(Modifier.height(14.dp))
            HorizontalDivider()
            Spacer(Modifier.height(10.dp))
            OutlinedButton(
                onClick = { openWledApp(ctx) },
                modifier = Modifier.fillMaxWidth().height(52.dp)
            ) {
                Icon(Icons.Default.OpenInNew, null, Modifier.size(18.dp))
                Spacer(Modifier.width(8.dp))
                Text("Open WLED app")
            }
            Text(
                "The full app has segments and playlists. These controls cover the " +
                    "everyday ones without leaving here.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 8.dp)
            )
        }

        Spacer(Modifier.height(130.dp))
    }

    if (showPicker && st != null) {
        ColorPickerDialog(
            initial = st.primary,
            onDismiss = { showPicker = false },
            onPick = { rgb ->
                vm.setColor("#%02X%02X%02X".format(rgb.first, rgb.second, rgb.third), rgb)
                showPicker = false
            }
        )
    }

    if (pickEffect) {
        SearchPicker(
            title = "Effect",
            items = ui.effects,
            selected = seg?.fx ?: 0,
            onPick = { vm.setEffect(it); pickEffect = false },
            onDismiss = { pickEffect = false }
        )
    }
    if (pickPalette) {
        SearchPicker(
            title = "Palette",
            items = ui.palettes,
            selected = seg?.pal ?: 0,
            onPick = { vm.setPalette(it); pickPalette = false },
            onDismiss = { pickPalette = false }
        )
    }
}

/**
 * While HyperHDR (or any E1.31/DDP source) streams pixels, WLED ignores its own state
 * and every control below becomes a no-op. Without this banner that looks like a bug,
 * so the condition is surfaced with the one-tap fix.
 */
@Composable
private fun LiveOverrideBanner(ui: WledUi, st: WledState, onSet: (Boolean) -> Unit) {
    val streaming = ui.info?.live == true
    val overridden = st.lor != 0
    if (!streaming && !overridden) return

    val source = ui.info?.lip?.takeIf { it.isNotBlank() } ?: "a realtime source"
    val proto = ui.info?.lm?.takeIf { it.isNotBlank() }?.let { " over $it" } ?: ""

    Surface(
        color = if (overridden) MaterialTheme.colorScheme.secondaryContainer
                else MaterialTheme.colorScheme.tertiaryContainer,
        shape = MaterialTheme.shapes.medium,
        modifier = Modifier.fillMaxWidth().padding(top = 10.dp)
    ) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(
                if (overridden) "You have control" else "HyperHDR is driving these LEDs",
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                color = if (overridden) MaterialTheme.colorScheme.onSecondaryContainer
                        else MaterialTheme.colorScheme.onTertiaryContainer
            )
            Text(
                if (overridden)
                    "Live data is being ignored, so the controls below apply. " +
                        "Release to let $source resume."
                else
                    "Streaming from $source$proto. Changes below will be overwritten " +
                        "until you take control.",
                style = MaterialTheme.typography.bodySmall,
                color = if (overridden) MaterialTheme.colorScheme.onSecondaryContainer
                        else MaterialTheme.colorScheme.onTertiaryContainer
            )
            Button(
                onClick = { onSet(!overridden) },
                modifier = Modifier.align(Alignment.End)
            ) {
                Text(if (overridden) "Release to HyperHDR" else "Take control")
            }
        }
    }
}

/** Launches the WLED Native app. Only reachable when the button is shown. */
private fun openWledApp(ctx: Context) {
    ctx.packageManager.getLaunchIntentForPackage(WLED_APP_PKG)?.let { ctx.startActivity(it) }
}

@Composable
private fun LabelledSlider(
    label: String,
    value: Int,
    range: ClosedFloatingPointRange<Float>,
    onCommit: (Int) -> Unit
) {
    // Local position while dragging; only the release hits the network, so a drag
    // does not fire dozens of requests at the ESP32.
    var local by remember(value) { mutableFloatStateOf(value.toFloat()) }
    Column {
        Row {
            Text(label, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
            Text(
                local.toInt().toString(),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant
            )
        }
        Slider(
            value = local,
            onValueChange = { local = it },
            onValueChangeFinished = { onCommit(local.toInt()) },
            valueRange = range
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SwatchRow(
    current: Triple<Int, Int, Int>,
    onPick: (String, Triple<Int, Int, Int>) -> Unit,
    onCustom: () -> Unit
) {
    val isPreset = WLED_SWATCHES.any { it.second == current }
    // FlowRow, not a horizontally scrolling Row: inside a HorizontalPager the pager's
    // nested-scroll pre-pass swallows sideways drags, so a scrolling row here is
    // unreachable — the swipe just flips the page. Wrapping shows them all anyway.
    FlowRow(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp)
    ) {
        WLED_SWATCHES.forEach { (name, rgb) ->
            val selected = rgb == current
            Box(
                Modifier
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(Color(rgb.first, rgb.second, rgb.third))
                    .border(
                        width = if (selected) 3.dp else 1.dp,
                        color = if (selected) MaterialTheme.colorScheme.primary
                                else MaterialTheme.colorScheme.outline.copy(alpha = 0.4f),
                        shape = CircleShape
                    )
                    .clickable { onPick(name, rgb) },
                contentAlignment = Alignment.Center
            ) {
                if (selected) Icon(Icons.Default.Check, null, tint = Color.Black, modifier = Modifier.size(20.dp))
            }
        }

        // Custom picker. Shows the live colour when it isn't one of the presets, so
        // a hand-picked shade still reads as the active one.
        Box(
            Modifier
                .size(44.dp)
                .clip(CircleShape)
                .background(
                    if (isPreset)
                        Brush.sweepGradient((0..6).map { Color.hsv(it * 60f, 1f, 1f) })
                    else
                        Brush.linearGradient(
                            listOf(
                                Color(current.first, current.second, current.third),
                                Color(current.first, current.second, current.third)
                            )
                        )
                )
                .border(
                    width = if (isPreset) 1.dp else 3.dp,
                    color = if (isPreset) MaterialTheme.colorScheme.outline.copy(alpha = 0.4f)
                            else MaterialTheme.colorScheme.primary,
                    shape = CircleShape
                )
                .clickable { onCustom() },
            contentAlignment = Alignment.Center
        ) {
            Icon(
                Icons.Default.Colorize,
                contentDescription = "Custom colour",
                tint = Color.Black,
                modifier = Modifier.size(20.dp)
            )
        }
    }
}

@Composable
private fun PickerRow(label: String, value: String, onClick: () -> Unit) {
    Card(Modifier.fillMaxWidth().clickable(onClick = onClick)) {
        Row(
            Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                label,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.weight(1f)
            )
            Text(value, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
        }
    }
}

/** 220 effects is far too many for a dropdown, so this is a searchable list. */
@Composable
private fun SearchPicker(
    title: String,
    items: List<String>,
    selected: Int,
    onPick: (Int) -> Unit,
    onDismiss: () -> Unit
) {
    var query by remember { mutableStateOf("") }
    val filtered = remember(query, items) {
        items.withIndex().filter { it.value.contains(query, ignoreCase = true) }
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("$title  (${items.size})") },
        text = {
            Column {
                OutlinedTextField(
                    value = query,
                    onValueChange = { query = it },
                    singleLine = true,
                    placeholder = { Text("Search") },
                    leadingIcon = { Icon(Icons.Default.Search, null) },
                    modifier = Modifier.fillMaxWidth()
                )
                Spacer(Modifier.height(8.dp))
                LazyColumn(Modifier.heightIn(max = 380.dp)) {
                    items(filtered) { (index, name) ->
                        Row(
                            Modifier
                                .fillMaxWidth()
                                .clickable { onPick(index) }
                                .padding(vertical = 12.dp, horizontal = 4.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(name, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                            if (index == selected) {
                                Icon(Icons.Default.Check, null, tint = MaterialTheme.colorScheme.primary)
                            }
                        }
                        HorizontalDivider()
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Close") } }
    )
}
