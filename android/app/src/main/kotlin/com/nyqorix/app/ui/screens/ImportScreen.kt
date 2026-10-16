package com.nyqorix.app.ui.screens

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
import com.nyqorix.app.data.ProfileFileReader
import com.nyqorix.app.ui.ImportResult
import com.nyqorix.app.ui.components.InfoRow
import com.nyqorix.app.ui.components.NoticeCard
import com.nyqorix.app.ui.components.SectionCard
import com.nyqorix.app.ui.components.Tone
import com.nyqorix.app.ui.components.accountLinks
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.ProfileFiles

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
            val resolver = context.contentResolver
            val refused = ProfileFiles.rejectReason(ProfileFileReader.displayName(resolver, uri))
            result = if (refused != null) {
                ImportResult.Invalid(refused)
            } else {
                // Profiles are small; anything larger than the format limit is refused.
                val content = ProfileFileReader.read(resolver, uri)
                if (content == null) ImportResult.Invalid("файл не прочитан или слишком большой") else onImport(content)
            }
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
                "Отсканируйте QR-код из Telegram-бота ${accountLinks.botHandle} (раздел «Устройства») или от администратора (команда nyqctl device add).",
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
                label = { Text("nyqorix://import/…") },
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
                "Файл профиля .nyqorix (бот присылает его как nyqorix-<имя>.nyqorix) или .json, полученный по защищённому каналу. Файл .nyqorix можно открыть и прямо из Telegram — приложение попросит подтвердить добавление.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            OutlinedButton(
                onClick = { openFile.launch(ProfileFiles.PICKER_MIME_TYPES.toTypedArray()) },
                modifier = Modifier.padding(top = 8.dp),
            ) { Text("Выбрать файл") }
        }
        Text(
            "Профиль содержит закрытые ключи этого устройства. Не публикуйте его и не используйте на нескольких устройствах — попросите отдельный профиль для каждого.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}
