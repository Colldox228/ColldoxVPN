package org.aethervpn.app.ui.screens

import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import org.aethervpn.app.ui.ImportResult
import org.aethervpn.app.ui.components.InfoRow
import org.aethervpn.app.ui.components.NoticeCard
import org.aethervpn.app.ui.components.SectionCard
import org.aethervpn.app.ui.components.Tone
import org.aethervpn.core.profile.Profile

@Composable
fun ImportScreen(hasProfile: Boolean, onImport: (String) -> ImportResult, onDone: () -> Unit) {
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    var text by remember { mutableStateOf("") }
    var result by remember { mutableStateOf<ImportResult?>(null) }

    fun submit(input: String) {
        result = onImport(input)
        // The pasted text contains private keys: do not keep it on screen.
        text = ""
    }

    val scan = rememberLauncherForActivityResult(ScanContract()) { r ->
        r.contents?.let(::submit)
    }
    val openFile = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
        if (uri != null) {
            val content = runCatching {
                context.contentResolver.openInputStream(uri)?.use { s ->
                    // Profiles are small; refuse anything larger than the format limit.
                    val buf = s.readNBytesCompat(Profile.MAX_INPUT + 1)
                    if (buf.size > Profile.MAX_INPUT) null else String(buf, Charsets.UTF_8)
                }
            }.getOrNull()
            result = if (content == null) ImportResult.Invalid("файл не прочитан или слишком большой") else onImport(content)
        }
    }

    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        when (val r = result) {
            is ImportResult.Ok -> {
                NoticeCard(
                    if (r.replaced) "Профиль заменён" else "Профиль добавлен",
                    "Ключи сохранены в зашифрованном хранилище устройства.",
                    Tone.INFO,
                )
                SectionCard(title = "Профиль") {
                    InfoRow("Поставщик", r.profile.provider)
                    InfoRow("Устройство", r.profile.deviceName)
                    InfoRow("Серверов", r.profile.servers.size.toString())
                    InfoRow(
                        "Способы",
                        r.profile.policy.allowedTransports.joinToString { transportLabel(it.id) }.ifEmpty { "по умолчанию" },
                    )
                }
                Button(onClick = onDone, modifier = Modifier.fillMaxWidth()) { Text("Готово") }
                return@Column
            }
            is ImportResult.Invalid -> NoticeCard("Профиль не принят", r.reason, Tone.ERROR)
            null -> Unit
        }
        if (hasProfile) {
            NoticeCard("Профиль уже есть", "Новый профиль заменит текущий. Активное подключение будет остановлено.", Tone.WARNING)
        }
        SectionCard(title = "QR-код") {
            Text(
                "Отсканируйте QR-код, который показал администратор (его выводит команда aetherctl device add).",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Button(
                onClick = {
                    scan.launch(
                        ScanOptions()
                            .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                            .setPrompt("Наведите камеру на QR-код профиля")
                            .setBeepEnabled(false)
                            .setOrientationLocked(false),
                    )
                },
                modifier = Modifier.padding(top = 8.dp),
            ) { Text("Сканировать") }
        }
        SectionCard(title = "Ссылка") {
            OutlinedTextField(
                value = text,
                onValueChange = { text = it.take(Profile.MAX_INPUT) },
                label = { Text("aether://import/…") },
                // Hidden like a password: the link contains private keys.
                visualTransformation = PasswordVisualTransformation(),
                singleLine = true,
                modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
            )
            Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = { clipboard.getText()?.text?.let { text = it.take(Profile.MAX_INPUT) } }) { Text("Вставить") }
                Button(onClick = { submit(text) }, enabled = text.isNotBlank()) { Text("Добавить") }
            }
        }
        SectionCard(title = "Файл") {
            Text(
                "Файл профиля (.aether или .json), полученный по защищённому каналу.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            OutlinedButton(onClick = { openFile.launch(arrayOf("*/*")) }, modifier = Modifier.padding(top = 8.dp)) { Text("Выбрать файл") }
        }
        Text(
            "Профиль содержит закрытые ключи этого устройства. Не публикуйте его и не используйте на нескольких устройствах — попросите отдельный профиль для каждого.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** InputStream.readNBytes is API 33+; minSdk is 26. */
private fun java.io.InputStream.readNBytesCompat(max: Int): ByteArray {
    val out = java.io.ByteArrayOutputStream()
    val buf = ByteArray(4096)
    while (out.size() < max) {
        val n = read(buf, 0, minOf(buf.size, max - out.size()))
        if (n < 0) break
        out.write(buf, 0, n)
    }
    return out.toByteArray()
}
