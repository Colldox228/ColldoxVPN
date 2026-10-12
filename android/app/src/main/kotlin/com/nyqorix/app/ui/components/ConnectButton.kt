package com.nyqorix.app.ui.components

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.nyqorix.app.ui.theme.NyqorixColors

enum class ButtonPhase { IDLE, BUSY, CONNECTED, ERROR }

/**
 * The main connect/disconnect control: a large ring that spins while
 * connecting and glows when the tunnel is up.
 */
@Composable
fun ConnectButton(phase: ButtonPhase, label: String, sublabel: String?, onClick: () -> Unit, modifier: Modifier = Modifier) {
    val color by animateColorAsState(
        when (phase) {
            ButtonPhase.IDLE -> NyqorixColors.Idle
            ButtonPhase.BUSY -> NyqorixColors.Secondary
            ButtonPhase.CONNECTED -> NyqorixColors.Primary
            ButtonPhase.ERROR -> NyqorixColors.Error
        },
        label = "ring-color",
    )
    val t = rememberInfiniteTransition(label = "ring")
    val angle by t.animateFloat(0f, 360f, infiniteRepeatable(tween(1200, easing = LinearEasing)), label = "spin")
    val pulse by t.animateFloat(0.92f, 1f, infiniteRepeatable(tween(1600), RepeatMode.Reverse), label = "pulse")

    Box(
        modifier
            .size(220.dp)
            .semantics { contentDescription = label }
            .clip(CircleShape)
            .clickable(onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.fillMaxSize().padding(8.dp)) {
            val stroke = 10.dp.toPx()
            val r = size.minDimension / 2 - stroke
            // Soft glow behind the ring.
            val glow = if (phase == ButtonPhase.CONNECTED) pulse else 0.85f
            drawCircle(
                Brush.radialGradient(listOf(color.copy(alpha = 0.28f), Color.Transparent), center, r * 1.15f * glow),
                radius = r * 1.15f,
            )
            drawCircle(NyqorixColors.Surface, radius = r)
            drawCircle(color.copy(alpha = 0.25f), radius = r, style = Stroke(stroke))
            if (phase == ButtonPhase.BUSY) {
                drawArc(
                    color, angle, 90f, useCenter = false,
                    topLeft = Offset(center.x - r, center.y - r), size = androidx.compose.ui.geometry.Size(r * 2, r * 2),
                    style = Stroke(stroke, cap = StrokeCap.Round),
                )
            } else {
                drawCircle(color, radius = r, style = Stroke(stroke))
            }
        }
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            Box(Modifier.size(14.dp).clip(CircleShape).background(color))
            Text(
                label,
                style = MaterialTheme.typography.titleLarge,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onSurface,
                textAlign = TextAlign.Center,
                modifier = Modifier.padding(top = 10.dp),
            )
            if (sublabel != null) {
                Text(
                    sublabel,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.padding(top = 4.dp, start = 24.dp, end = 24.dp),
                )
            }
        }
    }
}
