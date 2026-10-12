package org.aethervpn.app.ui.components

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.foundation.background
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.dp
import org.aethervpn.app.ui.theme.AetherColors
import org.aethervpn.app.vpn.RatePoint
import org.aethervpn.core.util.Format

/**
 * Throughput over the last minute, from the tunnel's own byte counters
 * (real traffic, not an estimate).
 */
@Composable
fun SpeedGraph(history: List<RatePoint>, modifier: Modifier = Modifier) {
    val peakBits = (history.maxOfOrNull { maxOf(it.down, it.up) } ?: 0.0) * 8
    Column(modifier) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Legend(AetherColors.Primary, "Загрузка")
                Legend(AetherColors.Secondary, "Отдача", Modifier.padding(start = 12.dp))
            }
            Text("пик ${Format.bitrate(peakBits)}", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Canvas(Modifier.fillMaxWidth().height(110.dp).padding(top = 8.dp)) {
            val grid = AetherColors.Outline
            for (i in 0..3) {
                val y = size.height * i / 3f
                drawLine(grid, Offset(0f, y), Offset(size.width, y), strokeWidth = 1f)
            }
            if (history.size < 2) return@Canvas
            // Fixed 60-second window; the newest sample is at the right edge.
            val slots = 60
            val max = (history.maxOf { maxOf(it.down, it.up) }).coerceAtLeast(1.0)
            fun x(i: Int) = size.width * (slots - history.size + i) / (slots - 1).toFloat()
            fun y(v: Double) = (size.height - (v / max * size.height * 0.92)).toFloat()
            fun series(sel: (RatePoint) -> Double): Path = Path().apply {
                history.forEachIndexed { i, p -> if (i == 0) moveTo(x(i), y(sel(p))) else lineTo(x(i), y(sel(p))) }
            }
            val down = series { it.down }
            val fill = Path().apply {
                addPath(down)
                lineTo(x(history.lastIndex), size.height)
                lineTo(x(0), size.height)
                close()
            }
            drawPath(fill, Brush.verticalGradient(listOf(AetherColors.Primary.copy(alpha = 0.35f), Color.Transparent)))
            drawPath(down, AetherColors.Primary, style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
            drawPath(series { it.up }, AetherColors.Secondary, style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
        }
    }
}

@Composable
private fun Legend(color: Color, text: String, modifier: Modifier = Modifier) {
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(8.dp).clip(CircleShape).background(color))
        Text(text, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(start = 4.dp))
    }
}
