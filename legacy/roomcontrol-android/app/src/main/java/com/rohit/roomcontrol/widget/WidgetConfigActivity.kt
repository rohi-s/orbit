package com.rohit.roomcontrol.widget

import android.app.Activity
import android.appwidget.AppWidgetManager
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.glance.appwidget.GlanceAppWidgetManager
import androidx.lifecycle.lifecycleScope
import com.rohit.roomcontrol.ui.RoomTheme
import kotlinx.coroutines.launch

/**
 * Runs when a single-control widget is added (and again if reconfigured), letting
 * the widget be pointed at any one command rather than shipping one widget per
 * control.
 */
class WidgetConfigActivity : ComponentActivity() {

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val appWidgetId = intent?.extras?.getInt(
            AppWidgetManager.EXTRA_APPWIDGET_ID,
            AppWidgetManager.INVALID_APPWIDGET_ID
        ) ?: AppWidgetManager.INVALID_APPWIDGET_ID

        // Backing out must leave no widget behind, so cancel is the default result.
        setResult(Activity.RESULT_CANCELED)
        if (appWidgetId == AppWidgetManager.INVALID_APPWIDGET_ID) {
            finish()
            return
        }

        setContent {
            RoomTheme {
                Surface {
                    CommandList { label, path ->
                        writeConfig(this, appWidgetId, label, path)
                        lifecycleScope.launch {
                            // Redraw immediately so it never shows the default first.
                            runCatching {
                                val glanceId = GlanceAppWidgetManager(this@WidgetConfigActivity)
                                    .getGlanceIdBy(appWidgetId)
                                LightWidget().update(this@WidgetConfigActivity, glanceId)
                            }
                            setResult(
                                Activity.RESULT_OK,
                                Intent().putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, appWidgetId)
                            )
                            finish()
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CommandList(onPick: (String, String) -> Unit) {
    LazyColumn(Modifier.fillMaxSize().padding(horizontal = 16.dp)) {
        item {
            Column(Modifier.padding(top = 24.dp, bottom = 8.dp)) {
                Text(
                    "Widget action",
                    style = MaterialTheme.typography.headlineSmall,
                    fontWeight = FontWeight.SemiBold
                )
                Text(
                    "This button will run whatever you pick.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
        }
        WIDGET_COMMANDS.forEach { (group, entries) ->
            item {
                Text(
                    group.uppercase(),
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(top = 18.dp, bottom = 4.dp)
                )
            }
            items(entries) { (label, path) ->
                Row(
                    Modifier
                        .fillMaxWidth()
                        .clickable { onPick(label, path) }
                        .padding(vertical = 14.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                }
                HorizontalDivider()
            }
        }
        item { Spacer(Modifier.height(32.dp)) }
    }
}
