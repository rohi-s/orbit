package dev.orbit.lift

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.*
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.orbit.lift.data.Repo
import dev.orbit.lift.data.Sync
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import dev.orbit.lift.ui.*
import java.time.LocalDate

/** Where the app is. Kept as a tiny sealed type rather than a nav library — there are four places. */
sealed interface Dest {
    data object Today : Dest
    data object Progress : Dest
    data object Body : Dest
    data object Pick : Dest
    data class Log(val exerciseId: Long) : Dest
}

class MainActivity : ComponentActivity() {

    private lateinit var repo: Repo

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        repo = Repo(this)

        // Push to the hub on launch, at most once a day, and only on a local network.
        //
        // Asked for as *"pressing sync button being on same network"* — the button exists on the
        // Body screen; this is the half that means you do not have to remember it. Silent either
        // way: a failed sync is not something to interrupt someone with on the way to the gym, and
        // the log is already safe on this phone regardless.
        CoroutineScope(Dispatchers.IO).launch {
            runCatching {
                if (Sync.onLocalNetwork(this@MainActivity) &&
                    Sync.lastSync(repo) != LocalDate.now().toString()) {
                    Sync.push(this@MainActivity, repo)
                }
            }
        }

        setContent {
            LiftTheme {
                var dest by remember { mutableStateOf<Dest>(Dest.Today) }
                // Bumped after every save so the screens behind re-query. Cheaper and far more
                // predictable than observing the database, for an app this size.
                var revision by remember { mutableIntStateOf(0) }
                val today = remember { LocalDate.now() }

                BackHandler(enabled = dest is Dest.Log || dest is Dest.Pick) { dest = Dest.Today }

                Box(
                    Modifier
                        .fillMaxSize()
                        .background(screenBrush())
                ) {
                    AnimatedContent(
                        targetState = dest,
                        transitionSpec = {
                            val forward = targetState is Dest.Log || targetState is Dest.Pick
                            (fadeIn(tween(220)) + slideInVertically(tween(280)) { h -> if (forward) h / 8 else -h / 12 })
                                .togetherWith(fadeOut(tween(160)))
                        },
                        label = "screen",
                    ) { d ->
                        when (d) {
                            is Dest.Today -> TodayScreen(
                                repo = repo, today = today, revision = revision,
                                onOpen = { dest = Dest.Log(it) },
                                onAdd = { dest = Dest.Pick },
                                onSaved = { revision++ },
                            )
                            is Dest.Pick -> PickerScreen(
                                repo = repo, today = today,
                                onPick = { dest = Dest.Log(it) },
                                onClose = { dest = Dest.Today },
                            )
                            is Dest.Progress -> ProgressScreen(repo, today, revision)
                            is Dest.Body -> BodyScreen(repo, today, revision) { revision++ }
                            is Dest.Log -> LogScreen(
                                repo = repo, exerciseId = d.exerciseId, today = today,
                                onDone = { dest = Dest.Today; revision++ },
                            )
                        }
                    }

                    if (dest !is Dest.Log && dest !is Dest.Pick) {
                        Box(
                            Modifier
                                .align(Alignment.BottomCenter)
                                .fillMaxWidth()
                                .height(150.dp)
                                .background(
                                    androidx.compose.ui.graphics.Brush.verticalGradient(
                                        0f to Color.Transparent,
                                        0.45f to Ink.bg.copy(alpha = 0.85f),
                                        1f to Ink.bg)),
                        )
                        NavBar(
                            current = dest,
                            onSelect = { dest = it },
                            modifier = Modifier.align(Alignment.BottomCenter),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun NavBar(current: Dest, onSelect: (Dest) -> Unit, modifier: Modifier = Modifier) {
    Row(
        modifier
            .windowInsetsPadding(WindowInsets.navigationBars)
            .padding(horizontal = 26.dp)
            .padding(bottom = 14.dp)
            .background(Ink.surfaceHi, RoundedCornerShape(26.dp))
            .background(
                androidx.compose.ui.graphics.Brush.verticalGradient(
                    listOf(Color.White.copy(alpha = 0.05f), Color.Transparent)),
                RoundedCornerShape(26.dp))
            .padding(horizontal = 8.dp, vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        NavItem("Today", Icons.Rounded.Bolt, current is Dest.Today) { onSelect(Dest.Today) }
        NavItem("Progress", Icons.Rounded.ShowChart, current is Dest.Progress) { onSelect(Dest.Progress) }
        NavItem("Body", Icons.Rounded.Person, current is Dest.Body) { onSelect(Dest.Body) }
    }
}

@Composable
private fun RowScope.NavItem(label: String, icon: ImageVector, on: Boolean, onClick: () -> Unit) {
    val bg by androidx.compose.animation.animateColorAsState(
        if (on) Ink.accent.copy(alpha = 0.18f) else Color.Transparent, tween(240), label = "navbg")
    val fg by androidx.compose.animation.animateColorAsState(
        if (on) Ink.accent else Ink.textFaint, tween(240), label = "navfg")
    Surface(
        onClick = onClick,
        color = bg,
        shape = RoundedCornerShape(20.dp),
        modifier = Modifier.weight(1f),
    ) {
        Column(
            Modifier.padding(vertical = 10.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(icon, label, tint = fg, modifier = Modifier.size(22.dp))
            Spacer(Modifier.height(3.dp))
            Text(label, color = fg, fontSize = 11.sp)
        }
    }
}
