package org.aethervpn.app.ui.screens

import android.content.Intent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.dp
import org.aethervpn.app.BuildConfig
import org.aethervpn.app.ui.theme.AetherColors
import org.aethervpn.app.ui.theme.MonoStyle

/** Diagnostic log. Lines are redacted when written (no keys, links or tokens). */
@Composable
fun LogScreen(lines: List<String>, onClear: () -> Unit) {
    val clipboard = LocalClipboardManager.current
    val context = LocalContext.current
    val list = rememberLazyListState()
    LaunchedEffect(lines.size) {
        if (lines.isNotEmpty()) list.scrollToItem(lines.lastIndex)
    }
    fun text() = "${BuildConfig.PRODUCT_NAME} ${BuildConfig.VERSION_NAME}\n" + lines.joinToString("\n")

    Column(Modifier.fillMaxSize()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = { clipboard.setText(AnnotatedString(text())) }) { Text("Копировать") }
            OutlinedButton(onClick = {
                val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text())
                context.startActivity(Intent.createChooser(send, "Отправить журнал"))
            }) { Text("Поделиться") }
            OutlinedButton(onClick = onClear) { Text("Очистить") }
        }
        if (lines.isEmpty()) {
            Text("Журнал пуст.", modifier = Modifier.padding(16.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        SelectionContainer(Modifier.weight(1f)) {
            LazyColumn(state = list, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 4.dp)) {
                items(lines) { line ->
                    val color = when (line.split(' ').getOrNull(1)) {
                        "W" -> AetherColors.Warning
                        "E" -> AetherColors.Error
                        else -> MaterialTheme.colorScheme.onSurface.copy(alpha = 0.85f)
                    }
                    Text(line, style = MonoStyle, color = color, modifier = Modifier.padding(vertical = 1.dp))
                }
            }
        }
    }
}
