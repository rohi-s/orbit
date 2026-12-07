package com.rohit.roomcontrol

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.outlined.AcUnit
import androidx.compose.material.icons.outlined.AutoAwesome
import androidx.compose.material.icons.outlined.Insights
import androidx.compose.material.icons.outlined.Lightbulb
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.viewmodel.compose.viewModel
import com.rohit.roomcontrol.ui.*
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent { RoomTheme { AppRoot() } }
    }
}

private enum class Tab(val label: String, val icon: ImageVector) {
    Room("Room", Icons.Outlined.Lightbulb),
    Ac("AC", Icons.Outlined.AcUnit),
    Wled("LEDs", Icons.Outlined.AutoAwesome),
    Schedules("Timers", Icons.Outlined.Schedule),
    Status("Status", Icons.Outlined.Insights)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppRoot(vm: RoomViewModel = viewModel(), wledVm: WledViewModel = viewModel()) {
    val ui by vm.ui.collectAsState()
    val wled by wledVm.ui.collectAsState()
    val roomToast by vm.toast.collectAsState()
    val wledToast by wledVm.toast.collectAsState()

    val pager = rememberPagerState(pageCount = { Tab.entries.size })
    val scope = rememberCoroutineScope()
    val tab = Tab.entries[pager.currentPage]

    var showSettings by remember { mutableStateOf(false) }
    var justAdded by remember { mutableStateOf<Int?>(null) }

    // One pill, fed by whichever view model spoke last.
    var pill by remember { mutableStateOf<Toast?>(null) }
    LaunchedEffect(roomToast) { roomToast?.let { pill = it; vm.consumeToast() } }
    LaunchedEffect(wledToast) { wledToast?.let { pill = it; wledVm.consumeToast() } }
    LaunchedEffect(pill) { if (pill != null) { delay(1900); pill = null } }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(tab.label, fontWeight = FontWeight.SemiBold)
                        SubtitleFor(tab, ui, wled)
                    }
                },
                actions = {
                    IconButton(onClick = { vm.refresh(); wledVm.refresh() }) {
                        Icon(Icons.Default.Refresh, contentDescription = "Refresh")
                    }
                    IconButton(onClick = { showSettings = true }) {
                        Icon(Icons.Default.Settings, contentDescription = "Settings")
                    }
                }
            )
        },
        bottomBar = {
            NavigationBar {
                Tab.entries.forEachIndexed { i, t ->
                    NavigationBarItem(
                        selected = pager.currentPage == i,
                        onClick = { scope.launch { pager.animateScrollToPage(i) } },
                        icon = { Icon(t.icon, contentDescription = t.label) },
                        label = { Text(t.label) },
                        alwaysShowLabel = false
                    )
                }
            }
        },
        floatingActionButton = {
            if (tab == Tab.Schedules) {
                ExtendedFloatingActionButton(
                    onClick = { vm.addAlarm()?.let { justAdded = it } },
                    icon = { Icon(Icons.Default.Add, null) },
                    text = { Text("Add") }
                )
            }
        }
    ) { pad ->
        Box(Modifier.fillMaxSize().padding(pad)) {
            HorizontalPager(state = pager, modifier = Modifier.fillMaxSize()) { page ->
                when (Tab.entries[page]) {
                    Tab.Room -> RoomScreen(vm)
                    Tab.Ac -> AcScreen(vm)
                    Tab.Wled -> WledScreen(wledVm, wled)
                    Tab.Schedules -> SchedulesScreen(vm, ui, justAdded)
                    Tab.Status -> StatusScreen(vm, ui)
                }
            }
            ToastPill(pill)
        }
    }

    if (showSettings) {
        SettingsDialog(
            roomHost = ui.host,
            wledHost = wled.host,
            onDismiss = { showSettings = false },
            onSave = { r, w ->
                if (r != ui.host) vm.setHost(r)
                if (w != wled.host) wledVm.setHost(w)
                showSettings = false
            }
        )
    }
}

@Composable
private fun SubtitleFor(tab: Tab, ui: UiState, wled: WledUi) {
    val (text, bad) = when (tab) {
        Tab.Wled -> if (wled.online) {
            val s = wled.state
            ("${if (s?.on == true) "on" else "off"}  ·  ${wled.host}") to false
        } else "offline — ${wled.host}" to true
        else -> if (ui.online) {
            val s = ui.status
            ("${s?.t ?: ""}  ·  ${ui.host}" + if (s?.sync == 0) "  ·  no NTP" else "") to false
        } else "offline — ${ui.host}" to true
    }
    Text(
        text,
        style = MaterialTheme.typography.labelSmall,
        color = if (bad) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant
    )
}

@Composable
private fun SettingsDialog(
    roomHost: String,
    wledHost: String,
    onDismiss: () -> Unit,
    onSave: (String, String) -> Unit
) {
    var room by remember { mutableStateOf(roomHost) }
    var wled by remember { mutableStateOf(wledHost) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Devices") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedTextField(
                    value = room,
                    onValueChange = { room = it },
                    singleLine = true,
                    label = { Text("Home automation (NodeMCU)") },
                    keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(keyboardType = KeyboardType.Uri)
                )
                OutlinedTextField(
                    value = wled,
                    onValueChange = { wled = it },
                    singleLine = true,
                    label = { Text("WLED") },
                    keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(keyboardType = KeyboardType.Uri)
                )
                Text(
                    "IP or mDNS name. Both must be on this WiFi.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
        },
        confirmButton = { TextButton(onClick = { onSave(room.trim(), wled.trim()) }) { Text("Save") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } }
    )
}
