package com.nyqorix.app.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nyqorix.app.BuildConfig
import com.nyqorix.app.data.Settings
import com.nyqorix.app.ui.components.AccountCard
import com.nyqorix.app.ui.components.InfoRow
import com.nyqorix.app.ui.components.SectionCard
import com.nyqorix.app.ui.components.accountLinks
import com.nyqorix.app.ui.theme.NyqorixColors
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.TransportKind
import java.text.DateFormat
import java.util.Date

@Composable
fun SettingsScreen(
    settings: Settings,
    profile: Profile?,
    backendAvailable: (String) -> Boolean,
    onUpdate: ((Settings) -> Settings) -> Unit,
    onOpenSystemVpnSettings: () -> Unit,
    onImport: () -> Unit,
    onDeleteProfile: () -> Unit,
    onOpenLog: () -> Unit,
    onOpenUrl: (String) -> Unit,
) {
    var confirmDelete by remember { mutableStateOf(false) }
    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Удалить профиль?") },
            text = { Text("VPN будет отключён, ключи этого устройства будут удалены с телефона. Чтобы подключиться снова, понадобится новый профиль от администратора.") },
            confirmButton = { TextButton(onClick = { confirmDelete = false; onDeleteProfile() }) { Text("Удалить", color = NyqorixColors.Error) } },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Отмена") } },
        )
    }

    // What the profile (administrator policy) permits at all, regardless of the toggle.
    val permitted: Set<String> = profile?.servers.orEmpty()
        .flatMap { profile!!.transportsFor(it, experimentalEnabled = true) }.map { it.id }.toSet()
    val experimentalPermitted = permitted.any { TransportKind.fromId(it)?.experimental == true }

    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        AccountCard(
            intro = "Подписка, баланс и устройства — в Telegram-боте ${accountLinks.botHandle}" +
                (if (accountLinks.cabinetUrl != null) " и в личном кабинете" else "") +
                ". После оплаты доступ восстанавливается в течение нескольких секунд, профиль менять не нужно.",
            onOpenUrl = onOpenUrl,
        )

        SectionCard(title = "Способ подключения") {
            val modes = listOf(Settings.AUTO) + TransportKind.entries.map { it.id }
            modes.forEach { id ->
                val kind = TransportKind.fromId(id)
                val reason: String? = when {
                    kind == null -> null
                    id !in permitted -> "не разрешено профилем"
                    !backendAvailable(id) -> "не входит в эту сборку"
                    kind.experimental && !settings.experimental -> "включите экспериментальный режим"
                    else -> null
                }
                val enabled = reason == null
                Row(
                    Modifier.fillMaxWidth().clickable(enabled = enabled) { onUpdate { s -> s.copy(transportMode = id) } }.padding(vertical = 2.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    RadioButton(selected = settings.transportMode == id, onClick = { onUpdate { s -> s.copy(transportMode = id) } }, enabled = enabled)
                    Column {
                        Text(
                            transportLabel(id) + if (id == Settings.AUTO) " (рекомендуется)" else "",
                            style = MaterialTheme.typography.bodyLarge,
                            color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                        val hint = reason ?: when (id) {
                            Settings.AUTO -> "Выбирает по измерениям и переключается, если способ перестал работать."
                            "wireguard" -> "Стабильный, проверенный протокол."
                            "nqx-quic" -> "Собственный протокол поверх QUIC (UDP)."
                            "nqx-tls" -> "Собственный протокол поверх TLS (TCP). Медленнее при потерях."
                            else -> ""
                        }
                        Text(hint, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
            if (settings.transportMode != Settings.AUTO) {
                Text(
                    "Выбран ручной режим: если этот способ не работает в сети, приложение не будет переключаться на другие.",
                    style = MaterialTheme.typography.bodySmall,
                    color = NyqorixColors.Warning,
                    modifier = Modifier.padding(top = 6.dp),
                )
            }
        }

        SectionCard(title = "Экспериментальный протокол NQX") {
            ToggleRow(
                "Разрешить NQX",
                when {
                    !experimentalPermitted -> "Профиль не разрешает экспериментальные способы."
                    !backendAvailable("nqx-quic") -> "NQX не входит в эту сборку приложения."
                    else -> "Nyqorix Transport (NQX) — собственный протокол проекта. Он использует стандартную криптографию (TLS 1.3, QUIC), но не проходил независимый аудит. Используйте его для тестов; основной вариант — WireGuard."
                },
                checked = settings.experimental,
                enabled = experimentalPermitted && backendAvailable("nqx-quic"),
            ) { on ->
                onUpdate { s ->
                    s.copy(
                        experimental = on,
                        transportMode = if (!on && TransportKind.fromId(s.transportMode)?.experimental == true) Settings.AUTO else s.transportMode,
                        preferredTransport = if (!on && TransportKind.fromId(s.preferredTransport ?: "")?.experimental == true) null else s.preferredTransport,
                    )
                }
            }
        }

        SectionCard(title = "Подключение") {
            ToggleRow(
                "Автоматически переподключаться",
                "При обрыве или смене сети. Попытки идут с увеличивающейся паузой и останавливаются, если сервер долго недоступен.",
                settings.autoReconnect,
            ) { on -> onUpdate { it.copy(autoReconnect = on) } }
            ToggleRow(
                "Не направлять локальную сеть в VPN",
                "Принтеры, роутер и другие устройства дома останутся доступны. Остальной трафик идёт через VPN.",
                settings.excludeLan,
            ) { on -> onUpdate { it.copy(excludeLan = on) } }
            Text(
                "Постоянная VPN и блокировка без VPN (kill switch) включаются в системных настройках Android: выберите ${BuildConfig.PRODUCT_NAME}, включите «Постоянная VPN» и «Блокировать соединения без VPN».",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 8.dp),
            )
            OutlinedButton(onClick = onOpenSystemVpnSettings, modifier = Modifier.padding(top = 8.dp)) { Text("Открыть настройки VPN Android") }
        }

        SectionCard(title = "DNS и IPv6") {
            val dns = profile?.dns.orEmpty()
            InfoRow("DNS-серверы", if (dns.isEmpty()) "—" else dns.joinToString(", "), mono = true)
            Text(
                "Пока VPN включён, DNS-запросы отправляются только этим серверам через туннель. Если сервер не выдал IPv6-адрес, IPv6-трафик блокируется, а не уходит мимо VPN.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp),
            )
        }

        SectionCard(title = "Профиль") {
            if (profile == null) {
                Text("Профиль не добавлен.", style = MaterialTheme.typography.bodyMedium)
                OutlinedButton(onClick = onImport, modifier = Modifier.padding(top = 8.dp)) { Text("Добавить профиль") }
            } else {
                InfoRow("Поставщик", profile.provider)
                InfoRow("Устройство", profile.deviceName)
                InfoRow("ID устройства", profile.deviceId, mono = true)
                InfoRow("Выдан", DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(profile.issuedAt * 1000)))
                InfoRow("Серверов", profile.servers.size.toString())
                Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(onClick = onImport) { Text("Заменить") }
                    OutlinedButton(onClick = { confirmDelete = true }) { Text("Удалить", color = NyqorixColors.Error) }
                }
            }
        }

        SectionCard(title = "О приложении") {
            InfoRow("Приложение", BuildConfig.PRODUCT_NAME)
            InfoRow("Версия", BuildConfig.VERSION_NAME)
            InfoRow("Протокол", "Nyqorix Transport (NQX)")
            InfoRow("Ревизия протокола", BuildConfig.NQX_REVISION.toString())
            InfoRow("Формат профиля", "v${BuildConfig.PROFILE_VERSION}")
            Row(
                Modifier.fillMaxWidth()
                    .clickable { onOpenUrl("https://t.me/${BuildConfig.TELEGRAM_HANDLE}") }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Telegram", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(
                    "${BuildConfig.TELEGRAM_NAME} · @${BuildConfig.TELEGRAM_HANDLE}",
                    style = MaterialTheme.typography.bodyMedium,
                    color = NyqorixColors.Primary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(start = 16.dp),
                )
            }
            Text(
                "Независимый аудит безопасности не проводился. Журнал не содержит ключей и ссылок профиля.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp),
            )
            OutlinedButton(onClick = onOpenLog, modifier = Modifier.padding(top = 8.dp)) { Text("Журнал") }
        }
    }
}

@Composable
private fun ToggleRow(title: String, hint: String, checked: Boolean, enabled: Boolean = true, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f).padding(end = 12.dp)) {
            Text(title, style = MaterialTheme.typography.bodyLarge)
            Text(hint, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Switch(checked = checked, onCheckedChange = onChange, enabled = enabled)
    }
}
