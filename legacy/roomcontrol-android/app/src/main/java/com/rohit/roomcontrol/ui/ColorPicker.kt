package com.rohit.roomcontrol.ui

import android.graphics.Color as AColor
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp

/** RGB -> HSV, using the platform helper so the round-trip matches Android's own. */
private fun rgbToHsv(rgb: Triple<Int, Int, Int>): FloatArray {
    val hsv = FloatArray(3)
    AColor.RGBToHSV(rgb.first, rgb.second, rgb.third, hsv)
    return hsv
}

private fun hsvToRgb(h: Float, s: Float, v: Float): Triple<Int, Int, Int> {
    val c = AColor.HSVToColor(floatArrayOf(h, s, v))
    return Triple(AColor.red(c), AColor.green(c), AColor.blue(c))
}

@Composable
fun ColorPickerDialog(
    initial: Triple<Int, Int, Int>,
    onDismiss: () -> Unit,
    onPick: (Triple<Int, Int, Int>) -> Unit
) {
    val start = remember(initial) { rgbToHsv(initial) }
    var hue by remember { mutableFloatStateOf(start[0]) }
    var sat by remember { mutableFloatStateOf(start[1]) }
    var value by remember { mutableFloatStateOf(start[2]) }

    val rgb = hsvToRgb(hue, sat, value)
    val preview = Color(rgb.first, rgb.second, rgb.third)

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Pick a colour") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {

                // ---- saturation / value field ------------------------------
                Canvas(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(180.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .pointerInput(Unit) {
                            detectTapGestures { p ->
                                sat = (p.x / size.width).coerceIn(0f, 1f)
                                value = 1f - (p.y / size.height).coerceIn(0f, 1f)
                            }
                        }
                        .pointerInput(Unit) {
                            detectDragGestures { change, _ ->
                                sat = (change.position.x / size.width).coerceIn(0f, 1f)
                                value = 1f - (change.position.y / size.height).coerceIn(0f, 1f)
                            }
                        }
                ) {
                    // white -> full hue across, then transparent -> black down
                    drawRect(
                        Brush.horizontalGradient(listOf(Color.White, Color.hsv(hue, 1f, 1f)))
                    )
                    drawRect(
                        Brush.verticalGradient(listOf(Color.Transparent, Color.Black))
                    )
                    val cx = sat * size.width
                    val cy = (1f - value) * size.height
                    drawCircle(Color.White, radius = 11f, center = Offset(cx, cy), style = androidx.compose.ui.graphics.drawscope.Stroke(width = 4f))
                    drawCircle(Color.Black, radius = 15f, center = Offset(cx, cy), style = androidx.compose.ui.graphics.drawscope.Stroke(width = 2f))
                }

                // ---- hue strip ---------------------------------------------
                Canvas(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(34.dp)
                        .clip(RoundedCornerShape(17.dp))
                        .pointerInput(Unit) {
                            detectTapGestures { p -> hue = (p.x / size.width).coerceIn(0f, 1f) * 360f }
                        }
                        .pointerInput(Unit) {
                            detectDragGestures { change, _ ->
                                hue = (change.position.x / size.width).coerceIn(0f, 1f) * 360f
                            }
                        }
                ) {
                    drawRect(
                        Brush.horizontalGradient(
                            (0..6).map { Color.hsv(it * 60f, 1f, 1f) }
                        )
                    )
                    val x = (hue / 360f) * size.width
                    drawCircle(
                        Color.White,
                        radius = size.height / 2.6f,
                        center = Offset(x.coerceIn(size.height / 2.6f, size.width - size.height / 2.6f), size.height / 2),
                        style = androidx.compose.ui.graphics.drawscope.Stroke(width = 5f)
                    )
                }

                // ---- preview + values ---------------------------------------
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Box(
                        Modifier
                            .size(46.dp)
                            .clip(CircleShape)
                            .background(preview)
                            .border(1.dp, MaterialTheme.colorScheme.outline, CircleShape)
                    )
                    Column {
                        Text(
                            "#%02X%02X%02X".format(rgb.first, rgb.second, rgb.third),
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            style = MaterialTheme.typography.bodyLarge
                        )
                        Text(
                            "R ${rgb.first}   G ${rgb.second}   B ${rgb.third}",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }

                Text(
                    "Brightness of the strip itself stays on the main slider — this sets the colour.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
        },
        confirmButton = { TextButton(onClick = { onPick(rgb) }) { Text("Apply") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } }
    )
}
