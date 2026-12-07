package dev.orbit.companion.ui

import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import dev.orbit.companion.MirrorConsentActivity
import dev.orbit.companion.MirrorOutActivity
import dev.orbit.companion.OrbitClient
import dev.orbit.companion.OrbitClipboard
import dev.orbit.companion.OrbitCost
import dev.orbit.companion.OrbitGrants
import dev.orbit.companion.OrbitMirrorService
import dev.orbit.companion.OrbitScreenGuard
import dev.orbit.companion.OrbitScreenMirror
import dev.orbit.companion.OrbitService
import dev.orbit.companion.OrbitWebcamService
import dev.orbit.companion.ScanActivity
import dev.orbit.companion.TrackpadActivity
import kotlinx.coroutines.launch

/**
 * More — real settings, with the diagnostics folded away.
 *
 * ## What this replaced
 *
 * The More tab was the app's original single page, moved wholesale when the shell was built: a
 * "Phase 1 pairing check" heading, the device id and certificate fingerprint as the first things on
 * screen, a "Phase 3 features" list printed in monospace as `OK` / `NEEDS` / `CANNOT`, and eleven
 * sections of prose with a button under each. Everything in it was true and most of it was needed —
 * but it read as a developer's test page, because it was one.
 *
 * The user's choice on 2026-09-25 was **real settings, diagnostics tucked away**. So:
 *
 * * Four groups a person would look for — the laptop, the things the phone can do for it, the screen
 *   passphrase, and what Android has been allowed — each one card of rows in the same shape as Home's.
 * * Each row says in one line what it does. The long "limits worth knowing" paragraphs are kept word
 *   for word, but under **About this phone**, collapsed, with the device id, the fingerprint and the
 *   battery calibration. They are the answers to "why did that not work", and that is when they are read.
 * * Nothing was dropped. Every button the old page had is a row or a panel here, and every grant still
 *   prints its literal Settings path when it is missing, because `OrbitGrants`' note is right that some
 *   of them cannot be reached any other way.
 *
 * ## Why the grants are re-read on resume
 *
 * Granting notification access means leaving for Settings and coming back; a screen still saying "not
 * allowed" on return would look like the grant had failed. [nonce] is bumped on every `ON_RESUME` and
 * every value read from the platform here is keyed on it.
 */
@Composable
internal fun SettingsScreen(client: OrbitClient, facts: LinkFacts, onMessage: (String) -> Unit) {
    val ctx = LocalContext.current
    var nonce by remember { mutableIntStateOf(0) }

    val owner = LocalLifecycleOwner.current
    DisposableEffect(owner) {
        val obs = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) nonce++
        }
        owner.lifecycle.addObserver(obs)
        onDispose { owner.lifecycle.removeObserver(obs) }
    }

    val grants = remember(nonce) { OrbitGrants.rows(ctx) }

    // `OrbitWebcamService.live` is a volatile flag, not observable state, and the camera takes one to
    // three seconds to open after the permission dialog closes — so it is polled, once a second, only
    // while this tab is composed. Reading a boolean is the whole cost.
    var webcamLive by remember { mutableStateOf(OrbitWebcamService.live) }
    LaunchedEffect(Unit) {
        while (true) {
            webcamLive = OrbitWebcamService.live
            kotlinx.coroutines.delay(1_000)
        }
    }

    val askPermission = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { nonce++ }

    // Camera has to be requested from an activity — a service cannot ask — and the webcam service checks
    // the grant before touching the camera, so starting it ungranted only produces a failure notification.
    // Hence: ask here, start only on the granted callback.
    val askCamera = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        nonce++
        if (granted) {
            ctx.startForegroundService(
                Intent(ctx, OrbitWebcamService::class.java)
                    .putExtra(OrbitWebcamService.EXTRA_LENS, "front")
            )
        } else {
            onMessage("Camera not allowed — the webcam cannot start without it")
        }
    }

    fun open(intent: Intent) = runCatching {
        ctx.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }.onFailure { onMessage("This phone would not open that screen") }

    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 16.dp)
            .padding(top = 4.dp, bottom = 32.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        // ── Laptop ──────────────────────────────────────────────────────────────────
        Group("Laptop") {
            LaptopRow(client, facts, onMessage)
        }

        // ── What the phone can do for the laptop ────────────────────────────────────
        Group("Use with the laptop") {
            SettingRow(
                icon = OrbitIcons.Clip,
                title = "Send clipboard",
                subtitle = "Laptop copies arrive by themselves; this sends the other way",
                onClick = {
                    // Orbit's window has focus while the user is tapping this, which is the whole
                    // reason a button here can read the clipboard at all.
                    onMessage(OrbitClipboard.message(OrbitClipboard.capture(ctx, haveWindowFocus = true)))
                },
            )
            Rule()
            SettingRow(
                icon = OrbitIcons.Scan,
                title = "Scan a document",
                subtitle = "Your camera app takes it; the laptop straightens and reads it",
                onClick = { open(Intent(ctx, ScanActivity::class.java)) },
            )
            Rule()
            SettingRow(
                icon = OrbitIcons.Trackpad,
                title = "Trackpad and keyboard",
                subtitle = "Input only — needs “orbitctl input on” on the laptop",
                onClick = { open(Intent(ctx, TrackpadActivity::class.java)) },
            )
            Rule()
            SettingRow(
                icon = OrbitIcons.Phone,
                title = "Mirror this screen",
                subtitle = "Android asks for consent each time Orbit starts",
                // Starts the consent activity, not the service. The grant has to come back through
                // an Activity result before any service may use it.
                onClick = { open(Intent(ctx, MirrorConsentActivity::class.java)) },
                trailing = {
                    StopChip {
                        ctx.stopService(Intent(ctx, OrbitMirrorService::class.java))
                        onMessage("Mirroring stopped")
                    }
                },
            )
            Rule()
            LaptopScreenRow(onOpen = { open(Intent(ctx, MirrorOutActivity::class.java)) })
            Rule()
            SettingRow(
                icon = OrbitIcons.Webcam,
                title = "Use as webcam",
                subtitle = OrbitWebcamService.lastError?.let { "Last attempt failed: $it" }
                    ?: "Front camera, as an ordinary webcam on the laptop",
                onClick = { askCamera.launch(android.Manifest.permission.CAMERA) },
                trailing = {
                    if (webcamLive) StopChip {
                        // Refused in words when there is nothing to stop, rather than sent anyway.
                        //
                        // `startForegroundService` obliges the callee to promote itself within five
                        // seconds, so a Stop delivered to a service with no session to end used to take
                        // the whole process down with `ForegroundServiceDidNotStartInTimeException`. The
                        // service discharges that obligation itself now; this check is what turns the
                        // remaining case into a sentence. `live`, not `running`: `running` waits for the
                        // first frame, and refusing a Stop while the camera opens would leave it on.
                        if (OrbitWebcamService.live) {
                            ctx.startForegroundService(
                                Intent(ctx, OrbitWebcamService::class.java)
                                    .setAction(OrbitWebcamService.ACTION_STOP)
                            )
                        } else {
                            onMessage("Nothing to stop — the webcam is not running")
                        }
                    }
                },
            )
        }

        // ── This phone's screen passphrase ──────────────────────────────────────────
        Group("Privacy") {
            PassphraseRow(nonce = nonce, onChanged = { nonce++ })
        }

        // ── What Android has allowed ────────────────────────────────────────────────
        Group("Permissions") {
            // "Cost reporting" needs no grant and is always granted; it is a stated zero, and it lives
            // under About with the calibration it describes rather than as a permission that is "on".
            val shown = grants.filterNot { it.feature == "Cost reporting" }
            shown.forEachIndexed { i, row ->
                if (i > 0) Rule(icons = false)
                GrantRow(
                    // `OrbitGrants` names this one for what it is to Android; this is what it is to a person.
                    title = if (row.feature.startsWith("Foreground")) "Ongoing notification" else row.feature,
                    state = when {
                        row.granted -> Grant.ON
                        row.impossible -> Grant.CANNOT
                        else -> Grant.NEEDED
                    },
                    // The literal path is kept when it is missing; it is the only place it is written.
                    detail = row.fix.takeIf { !row.granted && it.isNotEmpty() },
                    onClick = {
                        when {
                            row.granted || row.impossible -> Unit
                            row.feature.startsWith("Foreground") && Build.VERSION.SDK_INT >= 33 ->
                                askPermission.launch(android.Manifest.permission.POST_NOTIFICATIONS)
                            // Best-effort: some OEM builds do not expose this screen by intent, and the
                            // printed path still works.
                            row.intent != null -> open(row.intent)
                        }
                    },
                )
            }
            // Bluetooth has to be asked for from an activity, and the failure without it is silent in a
            // misleading way: `availableCommunicationDevices` still returns a list, just one with the
            // laptop missing from it — so call routing looks like it works and never offers the laptop.
            val btConnect = remember(nonce) { granted(ctx, android.Manifest.permission.BLUETOOTH_CONNECT) }
            Rule(icons = false)
            GrantRow(
                title = "Calls on the laptop",
                state = if (btConnect) Grant.ON else Grant.NEEDED,
                detail = if (btConnect) null else
                    "Bluetooth access, so a running call can be moved to the laptop. The laptop must " +
                        "also be paired to this phone as a Bluetooth headset.",
                onClick = {
                    if (!btConnect) askPermission.launch(android.Manifest.permission.BLUETOOTH_CONNECT)
                },
            )
            // A separate permission from BLUETOOTH_CONNECT, and not implied by it. Ungranted, the phone
            // simply never advertises and the laptop sits on "listening…" — which is why OrbitBeacon also
            // reports the refusal over the link.
            val btAdvertise = remember(nonce) { granted(ctx, android.Manifest.permission.BLUETOOTH_ADVERTISE) }
            Rule(icons = false)
            GrantRow(
                title = "Find this phone",
                state = if (btAdvertise) Grant.ON else Grant.NEEDED,
                detail = if (btAdvertise) null else
                    "A Bluetooth beacon while the laptop is hunting, so it can say warmer or colder.",
                onClick = {
                    if (!btAdvertise) askPermission.launch(android.Manifest.permission.BLUETOOTH_ADVERTISE)
                },
            )
            Rule(icons = false)
            SettingRow(
                icon = null,
                title = "Battery optimisation",
                subtitle = "Orbit does not ask to be exempt. Exempting it keeps the link up longer.",
                onClick = { open(OrbitGrants.batteryOptimisationIntent()) },
                trailing = { Chevron() },
            )
        }

        AboutGroup(client, nonce)
    }
}

// ── Laptop ──────────────────────────────────────────────────────────────────────────────────────

/**
 * The laptop this phone trusts, and the pairing flow behind it.
 *
 * The flow is the old `PairingScreen`'s, unchanged in what it does: listen for an announcement, connect,
 * show the certificate fingerprint, and pin it only on Trust. It is behind the row now rather than the
 * first thing the app shows, because pairing happens once and the tab is opened many times.
 */
@Composable
private fun LaptopRow(client: OrbitClient, facts: LinkFacts, onMessage: (String) -> Unit) {
    val ctx = LocalContext.current
    val c = Orbit.colors
    val scope = rememberCoroutineScope()
    // Open by default only when there is nothing paired: then pairing is the one thing this tab is for.
    var open by rememberSaveable { mutableStateOf(!facts.paired) }
    var status by remember { mutableStateOf<String?>(null) }
    var peerLine by remember { mutableStateOf<String?>(null) }
    var peerFp by remember { mutableStateOf<String?>(null) }
    // Keep the peer id, not just its display line — pinning is keyed on it.
    var peerId by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }

    SettingRow(
        icon = OrbitIcons.Laptop,
        title = facts.laptopName ?: "No laptop paired",
        subtitle = when {
            facts.up -> "Connected · ${facts.transport.label}"
            facts.paired -> "Paired, not answering right now"
            else -> "Pair one to get started"
        },
        onClick = { open = !open },
        trailing = {
            Box(
                Modifier.size(8.dp).background(
                    when {
                        facts.up -> c.connected
                        facts.paired -> c.warning
                        else -> c.noDaemon
                    },
                    RoundedCornerShape(Orbit.radii.pill),
                )
            )
            Spacer(Modifier.width(10.dp))
            Chevron(open)
        },
    )
    Reveal(open) {
        Column(
            Modifier.padding(start = 16.dp, end = 16.dp, bottom = 14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                if (facts.paired) "Pairing again replaces nothing until you press Trust."
                else "Run “orbitctl announce” on the laptop, then tap Find laptop.",
                style = Orbit.type.metricSmall,
            )
            Button(
                enabled = !busy,
                onClick = {
                    busy = true
                    status = "Listening for the laptop (30 s) — run “orbitctl announce” there"
                    peerLine = null; peerFp = null
                    scope.launch {
                        val found = client.awaitAnnouncement()
                        if (found == null) {
                            status = "Nothing heard. Check both are on the same network (or USB " +
                                "tethering) and that the daemon is running."
                            busy = false
                            return@launch
                        }
                        val (peer, addr) = found
                        peerId = peer.deviceId
                        peerLine = "${peer.deviceName} (${peer.deviceType}) at ${addr.hostAddress}"
                        status = "Heard it — connecting…"
                        when (val r = client.connect(peer, addr)) {
                            is OrbitClient.ConnectResult.Ok -> {
                                peerFp = r.fingerprint
                                status = if (r.pinned)
                                    "Connected. The certificate matches the one already trusted."
                                else
                                    "Connected to a new laptop. Compare this fingerprint with " +
                                        "“orbitctl identity” on the laptop, then Trust."
                            }
                            is OrbitClient.ConnectResult.Failed ->
                                status = "Connection failed: ${r.reason}"
                        }
                        busy = false
                    }
                },
            ) { Text(if (busy) "Listening…" else "Find laptop") }
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            status?.let { Text(it, fontSize = 13.sp, color = c.fg) }
            peerLine?.let { Text(it, style = Orbit.type.metricSmall) }
            peerFp?.let { fp ->
                SelectionContainer {
                    Text(fp, fontFamily = FontFamily.Monospace, fontSize = 11.sp, color = c.fg)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Button(
                        enabled = peerId != null,
                        onClick = {
                            peerId?.let { id ->
                                client.pin(id, fp)
                                // Hand off to the foreground service so the link survives this screen
                                // being closed.
                                ctx.startForegroundService(Intent(ctx, OrbitService::class.java))
                                status = "Trusted. Future connections need exactly this certificate."
                                onMessage("Laptop trusted")
                            }
                        },
                    ) { Text("Trust") }
                    OutlinedButton(onClick = { peerFp = null; status = "Not trusted." }) { Text("Reject") }
                }
            }
        }
    }
}

// ── Show the laptop's screen ────────────────────────────────────────────────────────────────────

@Composable
private fun LaptopScreenRow(onOpen: () -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var open by rememberSaveable { mutableStateOf(false) }
    var laptopPass by remember { mutableStateOf("") }

    SettingRow(
        icon = OrbitIcons.Mirror,
        title = "Show the laptop's screen",
        subtitle = "A second display sized to this phone",
        onClick = { open = !open },
        trailing = { Chevron(open) },
    )
    Reveal(open) {
        Column(
            Modifier.padding(start = 16.dp, end = 16.dp, bottom = 14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Button(onClick = onOpen) { Text("Show laptop screen") }
            OutlinedTextField(
                value = laptopPass,
                onValueChange = { laptopPass = it },
                label = { Text("the laptop's screen passphrase") },
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                modifier = Modifier.fillMaxWidth(),
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = {
                    OrbitScreenMirror.rememberLaptopPassphrase(laptopPass)
                    scope.launch { OrbitScreenMirror.requestLaptopScreen(ctx) }
                }) { Text("Ask the laptop") }
                OutlinedButton(onClick = { OrbitScreenMirror.forgetLaptopPassphrase() }) { Text("Forget") }
            }
            Text(
                "Proves the passphrase without sending it. The laptop only agrees once its own switch " +
                    "is on — “orbitctl screen allow on”.",
                style = Orbit.type.metricSmall,
            )
        }
    }
}

// ── This phone's screen passphrase ──────────────────────────────────────────────────────────────

/**
 * The passphrase guarding **this phone's** screen, and whether the laptop may start mirroring it.
 *
 * Carried over from the old page with its fix intact. `OrbitScreenGuard.setPassphrase` refuses to
 * *replace* a passphrase without the current one, and the old screen always passed `null` — so once one
 * existed, Set silently failed on every press while the old passphrase stayed in force (reported
 * 2026-08-26). Which fields appear therefore depends on whether one is already set.
 */
@Composable
private fun PassphraseRow(nonce: Int, onChanged: () -> Unit) {
    val ctx = LocalContext.current
    val c = Orbit.colors
    // The guard's derivation is deliberately slow; it must not run on the main thread.
    val scope = rememberCoroutineScope()
    var open by rememberSaveable { mutableStateOf(false) }
    var phonePass by remember { mutableStateOf("") }
    var newPass by remember { mutableStateOf("") }
    var note by remember { mutableStateOf<String?>(null) }

    val alreadySet = remember(nonce) { OrbitScreenGuard.hasPassphrase(ctx) }
    val allows = remember(nonce) { OrbitScreenGuard.allowsRemote(ctx) }

    SettingRow(
        icon = OrbitIcons.Unlock,
        title = "Screen passphrase",
        subtitle = when {
            !alreadySet -> "Not set — the laptop cannot start mirroring this phone"
            allows -> "Set · the laptop may start mirroring this phone"
            else -> "Set · laptop-started mirroring is off"
        },
        onClick = { open = !open },
        trailing = { Chevron(open) },
    )
    Reveal(open) {
        Column(
            Modifier.padding(start = 16.dp, end = 16.dp, bottom = 14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                "Guards this phone's screen. The laptop has to prove it knows this passphrase before it " +
                    "can start mirroring here, and the passphrase itself is never sent. The laptop has its " +
                    "own, separate one.",
                style = Orbit.type.metricSmall,
            )
            OutlinedTextField(
                value = phonePass,
                onValueChange = { phonePass = it },
                // Says which passphrase: there are two on this tab and the other belongs to the laptop.
                label = { Text(if (alreadySet) "this phone's current passphrase" else "this phone's new passphrase") },
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                modifier = Modifier.fillMaxWidth(),
            )
            if (alreadySet) {
                OutlinedTextField(
                    value = newPass,
                    onValueChange = { newPass = it },
                    label = { Text("change it to (leave empty to keep)") },
                    singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    onClick = {
                        scope.launch {
                            // Six characters minimum is the guard's rule, and its message is used so
                            // there is one source of truth for it.
                            val r = if (alreadySet) OrbitScreenGuard.setPassphrase(ctx, phonePass, newPass)
                            else OrbitScreenGuard.setPassphrase(ctx, null, phonePass)
                            note = r.fold(
                                { "Passphrase set — this is the one the laptop must be given" },
                                { it.message ?: "failed" },
                            )
                            if (r.isSuccess) newPass = ""
                            onChanged()
                        }
                    },
                    enabled = if (alreadySet) newPass.isNotEmpty() else phonePass.isNotEmpty(),
                ) { Text(if (alreadySet) "Change" else "Set") }
                OutlinedButton(
                    onClick = {
                        scope.launch {
                            val r = OrbitScreenGuard.setAllowRemote(ctx, phonePass, true)
                            note = r.fold({ "The laptop may now start mirroring this screen" }, { it.message ?: "failed" })
                            onChanged()
                        }
                    },
                    enabled = phonePass.isNotEmpty(),
                ) { Text("Allow laptop") }
                OutlinedButton(
                    onClick = {
                        scope.launch {
                            val r = OrbitScreenGuard.setAllowRemote(ctx, phonePass, false)
                            note = r.fold({ "Laptop-started mirroring is off" }, { it.message ?: "failed" })
                            onChanged()
                        }
                    },
                    enabled = phonePass.isNotEmpty(),
                ) { Text("Block") }
            }
            // Full size, not a caption: every one of these lines is a confirmation or the reason
            // something was refused, and a quiet refusal is what hid the bug above.
            note?.let { Text(it, fontSize = 13.sp, color = c.fg) }
        }
    }
}

// ── About this phone ────────────────────────────────────────────────────────────────────────────

/**
 * The diagnostics, and the long explanations, collapsed by default.
 *
 * The explanations are the old page's text, kept because each one answers a question the user will only
 * have when something did not work — "why can the clipboard not go automatically", "why is the webcam
 * sideways". Folded, they cost one row; deleted, they would cost an evening.
 */
@Composable
private fun AboutGroup(client: OrbitClient, nonce: Int) {
    val ctx = LocalContext.current
    val c = Orbit.colors
    var open by rememberSaveable { mutableStateOf(false) }
    val calibration = remember(nonce) { OrbitCost.calibrationLine(ctx) }

    Group("About this phone") {
        SettingRow(
            icon = null,
            title = "Device details and how things work",
            subtitle = "Identity, battery calibration, and the limits of each feature",
            onClick = { open = !open },
            trailing = { Chevron(open) },
        )
        Reveal(open) {
            Column(
                Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Fact("Device id") {
                    SelectionContainer {
                        Text(client.deviceId, fontFamily = FontFamily.Monospace, fontSize = 11.sp, color = c.fg)
                    }
                }
                Fact("Certificate fingerprint") {
                    SelectionContainer {
                        Text(client.fingerprint, fontFamily = FontFamily.Monospace, fontSize = 11.sp, color = c.fg)
                    }
                }
                Fact("Battery cost") {
                    // Printed verbatim from OrbitCost, which never fabricates a figure. Until both buckets
                    // are full this says so, and no current is reported to the laptop either.
                    Text(calibration, style = Orbit.type.metricSmall)
                }
                for ((title, body) in EXPLANATIONS) {
                    Fact(title) { Text(body, style = Orbit.type.metricSmall) }
                }
            }
        }
    }
}

/** The old page's "limits worth knowing", kept word for word where the words were right. */
private val EXPLANATIONS = listOf(
    "Clipboard" to
        "Copy on the laptop and it is on this phone straight away. The other direction needs one tap: " +
        "select text and tap \"Send to laptop\" in the selection toolbar (under ⋮ on this phone), or " +
        "\"Send clipboard\" on Orbit's notification. It cannot be automatic — since Android 10 only the " +
        "app you are looking at, or the keyboard, may read the clipboard, and every background read was " +
        "refused when measured on this phone. The selection route never reads the clipboard at all, so " +
        "it is the one that never fails. Nothing is sent while the screen is locked; Orbit refuses rather " +
        "than sending it later, when it would no longer be what you meant.",
    "Document scanner" to
        "Your normal camera app takes the photo and the laptop finds the page, straightens it, cleans it " +
        "up and can read the text. Orbit does not ask for camera permission for this.",
    "Calls on the laptop" to
        "While a call is running — normal or WhatsApp — Orbit puts buttons in the notification shade to " +
        "move it between the earpiece, the speaker and the laptop. The laptop has to be paired to this " +
        "phone as a Bluetooth headset, because that is the path the audio and microphone actually take; " +
        "Orbit only chooses it.",
    "Finding this phone" to
        "The laptop can ring this phone, and can play warmer/colder while you walk around. That is signal " +
        "strength, not distance — a wall or your own body changes it as much as halving the range does — " +
        "so it says warmer or colder and never metres.",
    "Screen mirroring" to
        "Video goes over a second, binary connection, not the message channel. Android shows its own " +
        "capture confirmation once per app run and that cannot be skipped. While it runs there is a " +
        "notification saying Orbit is presenting your screen — a capture notice that does not say Orbit " +
        "is something else. If the laptop refuses, the reason is in its journal; mirroring is off by " +
        "default there too.",
    "The laptop's screen" to
        "Letterboxed, not stretched: a landscape desktop on a portrait phone leaves bands, and turning " +
        "the phone sideways fills it without interrupting the stream. It stops when you leave the screen, " +
        "because a video nobody can see still costs both batteries.",
    "Trackpad" to
        "Only input is sent, no video. The laptop never acknowledges the events it applies or refuses, so " +
        "the laptop's pointer is the feedback and “orbitctl input status” there has the counters. The " +
        "pointer moves by relative motion like a real touchpad, so pushing it to a corner is a swipe, " +
        "not a tap.",
    "Webcam" to
        "The one feature that opens the camera directly, so Android asks, and while it runs there is a " +
        "notification with Stop and the camera indicator is lit. The picture is not rotated on the phone: " +
        "sensors are natively landscape, and rotating here would cost battery on the device with least to " +
        "spare, so the laptop does it if needed.",
    "Cost reporting" to
        "Needs no permission. The figures come from this phone's own battery counters, and none is sent " +
        "until the calibration above has measured it.",
    "Battery optimisation" to
        "Orbit is not exempt and does not ask to be. Exempting it makes the link survive longer between " +
        "reconnects; leaving it optimised is the configuration the cost figures describe.",
)

// ── Building blocks ─────────────────────────────────────────────────────────────────────────────

/** A section heading and one card of rows — the same heading style Home's sections use. */
@Composable
private fun Group(title: String, content: @Composable ColumnScope.() -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            title.uppercase(),
            style = Orbit.type.section,
            modifier = Modifier.padding(start = 4.dp, top = 10.dp),
        )
        Column(
            Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(Orbit.radii.card))
                .background(Orbit.colors.card),
            content = content,
        )
    }
}

/**
 * One row: an optional icon, a title, one line saying what it does, and whatever sits at the end.
 *
 * A card is either all icons or none: the icon column is only laid out when there is an icon, so a card
 * of permissions starts its titles at the card's edge rather than behind 34dp of nothing.
 */
@Composable
private fun SettingRow(
    icon: ImageVector?,
    title: String,
    subtitle: String?,
    onClick: (() -> Unit)?,
    trailing: (@Composable RowScope.() -> Unit)? = null,
) {
    val c = Orbit.colors
    Row(
        Modifier
            .fillMaxWidth()
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .heightIn(min = 60.dp)
            .padding(horizontal = 16.dp, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Box(Modifier.width(34.dp), contentAlignment = Alignment.CenterStart) {
                Icon(icon, null, Modifier.size(20.dp), tint = c.fg)
            }
        }
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, fontSize = 14.5f.sp, fontWeight = FontWeight.SemiBold, color = c.fg)
            if (subtitle != null) Text(subtitle, style = Orbit.type.metricSmall)
        }
        if (trailing != null) {
            Spacer(Modifier.width(10.dp))
            trailing()
        }
    }
}

private enum class Grant { ON, NEEDED, CANNOT }

/**
 * A permission, with its state as a chip rather than as `OK` / `NEEDS` / `CANNOT` in monospace.
 *
 * Three states, still. "Not on this phone" is a fact about the device and must not read as a chore the
 * user has failed to do, so it is drawn dim rather than in the accent that means "tap here".
 */
@Composable
private fun GrantRow(title: String, state: Grant, detail: String?, onClick: () -> Unit) {
    val c = Orbit.colors
    Column(Modifier.fillMaxWidth().clickable(enabled = state == Grant.NEEDED, onClick = onClick)) {
        SettingRow(
            icon = null,
            title = title,
            subtitle = null,
            onClick = null,
            trailing = {
                val (label, bg, fg) = when (state) {
                    Grant.ON -> Triple("Allowed", c.okSoft, c.okText)
                    Grant.NEEDED -> Triple("Allow", c.accentSoft, c.accentText)
                    Grant.CANNOT -> Triple("Not on this phone", c.chip, c.dim)
                }
                StateChip(label, bg, fg)
            },
        )
        if (detail != null) {
            Text(
                detail,
                style = Orbit.type.metricSmall,
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, bottom = 12.dp).offset(y = (-6).dp),
            )
        }
    }
}

@Composable
private fun StateChip(label: String, bg: Color, fg: Color) {
    Text(
        label,
        fontSize = 12.sp,
        fontWeight = FontWeight.Bold,
        color = fg,
        modifier = Modifier
            .background(bg, RoundedCornerShape(Orbit.radii.pill))
            .padding(horizontal = 11.dp, vertical = 5.dp),
    )
}

/** A small secondary action at the end of a row, for the two features that run until stopped. */
@Composable
private fun StopChip(onClick: () -> Unit) {
    val c = Orbit.colors
    Text(
        "Stop",
        fontSize = 12.sp,
        fontWeight = FontWeight.Bold,
        color = c.fg,
        modifier = Modifier
            .clip(RoundedCornerShape(Orbit.radii.pill))
            .background(c.chip)
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 6.dp),
    )
}

/** Points right for a link out, down for a panel that is open. Rotates rather than swapping glyphs. */
@Composable
private fun Chevron(open: Boolean? = null) {
    val turn by animateFloatAsState(
        targetValue = if (open == true) 90f else 0f,
        animationSpec = orbitSpec(OrbitMotion.MORPH),
        label = "chevron",
    )
    Icon(OrbitIcons.Chevron, null, Modifier.size(16.dp).rotate(turn), tint = Orbit.colors.dim)
}

/** A hairline between rows, inset to where the titles start so it does not cut through the icons. */
@Composable
private fun Rule(icons: Boolean = true) {
    HorizontalDivider(
        Modifier.padding(start = if (icons) 50.dp else 16.dp),
        thickness = 1.dp,
        color = Orbit.colors.line,
    )
}

/** A panel that grows out of the row above it. Snaps under reduced motion, as every `orbitSpec` does. */
@Composable
private fun Reveal(visible: Boolean, content: @Composable () -> Unit) {
    AnimatedVisibility(
        visible = visible,
        enter = expandVertically(orbitSpec(OrbitMotion.EXPAND, overshoot = false)) +
            fadeIn(orbitSpec(OrbitMotion.EXPAND, overshoot = false)),
        exit = shrinkVertically(orbitSpec(OrbitMotion.MORPH, overshoot = false)) +
            fadeOut(orbitSpec(OrbitMotion.MORPH, overshoot = false)),
    ) { content() }
}

@Composable
private fun Fact(title: String, body: @Composable () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Text(title, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Orbit.colors.fg)
        body()
    }
}

private fun granted(ctx: android.content.Context, permission: String): Boolean =
    Build.VERSION.SDK_INT < 31 ||
        ContextCompat.checkSelfPermission(ctx, permission) == PackageManager.PERMISSION_GRANTED
