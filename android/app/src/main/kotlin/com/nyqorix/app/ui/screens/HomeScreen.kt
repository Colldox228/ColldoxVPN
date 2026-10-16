package com.nyqorix.app.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.nyqorix.app.data.Settings
import com.nyqorix.app.ui.SpeedState
import com.nyqorix.app.ui.components.AccountCard
import com.nyqorix.app.ui.components.ButtonPhase
import com.nyqorix.app.ui.components.ConnectButton
import com.nyqorix.app.ui.components.InfoRow
import com.nyqorix.app.ui.components.NoticeCard
import com.nyqorix.app.ui.components.SectionCard
import com.nyqorix.app.ui.components.SpeedGraph
import com.nyqorix.app.ui.components.StatTile
import com.nyqorix.app.ui.components.Tone
import com.nyqorix.app.ui.components.accountLinks
import com.nyqorix.app.ui.theme.NyqorixColors
import com.nyqorix.app.vpn.Traffic
import com.nyqorix.app.vpn.TunnelState
import com.nyqorix.core.account.AccountLinks
import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.text.Messages
import com.nyqorix.core.util.Format
import kotlinx.coroutines.delay
import java.util.Locale

fun transportLabel(id: String): String = when (id) {
    "wireguard" -> "WireGuard"
    "nqx-quic" -> "NQX/QUIC (эксперимент.)"
    "nqx-tls" -> "NQX/TLS (эксперимент.)"
    Settings.AUTO -> "Автоматически"
    else -> id
}

@Composable
fun HomeScreen(
    state: TunnelState,
    traffic: Traffic,
    profile: Profile?,
    settings: Settings,
    networkAvailable: Boolean,
    speed: SpeedState,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    onImport: () -> Unit,
    onServers: () -> Unit,
    onDiagnostics: () -> Unit,
    onSpeedTest: (() -> Unit)?,
    onOpenUrl: (String) -> Unit,
) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        if (profile == null) {
            NoProfile(onImport, onOpenUrl)
            return@Column
        }

        val (phase, label, sub) = buttonModel(state)
        Spacer(Modifier.height(4.dp))
        ConnectButton(
            phase = phase,
            label = label,
            sublabel = sub,
            onClick = {
                when (state) {
                    is TunnelState.Disconnected, is TunnelState.Failed -> onConnect()
                    else -> onDisconnect()
                }
            },
        )
        if (!networkAvailable && state !is TunnelState.Connected) {
            Text(
                "Нет подключения к интернету",
                style = MaterialTheme.typography.bodyMedium,
                color = NyqorixColors.Warning,
            )
        }

        if (state is TunnelState.Failed) {
            NoticeCard(state.title, state.hint, if (state.permanent) Tone.ERROR else Tone.WARNING) {
                if (AccountLinks.needsRenewal(state.kind)) {
                    // Permanent: the app does not retry by itself. After renewing, the same
                    // profile works again within seconds — one tap on «Повторить» reconnects.
                    RenewActions(onOpenUrl, onConnect)
                } else {
                    Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (!state.permanent || state.kind == FailureKind.LOCAL_ERROR) {
                            Button(onClick = onConnect) { Text("Повторить") }
                        }
                        OutlinedButton(onClick = onDiagnostics) { Text("Диагностика") }
                    }
                }
            }
        }
        if (state is TunnelState.Reconnecting) {
            val (title, hint) = state.reason?.let { Messages.failure(it) } ?: ("Соединение потеряно" to "")
            NoticeCard(title, hint, Tone.WARNING)
        }

        ServerCard(state, profile, settings, onServers)

        if (state is TunnelState.Connected) {
            ConnectedDetails(state, traffic, speed, onSpeedTest)
        }
    }
}

private data class ButtonModel(val phase: ButtonPhase, val label: String, val sub: String?)

@Composable
private fun buttonModel(state: TunnelState): ButtonModel = when (state) {
    TunnelState.Disconnected -> ButtonModel(ButtonPhase.IDLE, "Подключить", "Нажмите, чтобы включить VPN")
    is TunnelState.Connecting -> ButtonModel(
        ButtonPhase.BUSY,
        "Подключение…",
        "${state.serverName} · ${transportLabel(state.transport)}" + if (state.attempt > 1) " · попытка ${state.attempt}" else "",
    )
    is TunnelState.Connected -> {
        // Ticking session timer.
        var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
        LaunchedEffect(state.sinceMillis) {
            while (true) {
                now = System.currentTimeMillis()
                delay(1_000)
            }
        }
        ButtonModel(ButtonPhase.CONNECTED, "Защищено", Format.duration(((now - state.sinceMillis) / 1000).coerceAtLeast(0)))
    }
    is TunnelState.Reconnecting -> ButtonModel(
        ButtonPhase.BUSY,
        "Переподключение",
        "через ${((state.retryInMs + 999) / 1000)} с · нажмите, чтобы отменить",
    )
    TunnelState.WaitingForNetwork -> ButtonModel(ButtonPhase.BUSY, "Ожидание сети", "Подключимся, когда появится интернет")
    is TunnelState.Failed -> ButtonModel(ButtonPhase.ERROR, "Не подключено", "Нажмите, чтобы попробовать снова")
}

/** Error card actions when the subscription is not active (docs/PORTAL_DESIGN.md §2.3). */
@Composable
private fun RenewActions(onOpenUrl: (String) -> Unit, onRetry: () -> Unit) {
    Button(
        onClick = { onOpenUrl(accountLinks.botUrl) },
        modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
    ) { Text("Продлить в Telegram") }
    Row(Modifier.fillMaxWidth().padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(onClick = onRetry, modifier = Modifier.weight(1f)) { Text("Повторить") }
        accountLinks.cabinetUrl?.let { url ->
            OutlinedButton(onClick = { onOpenUrl(url) }, modifier = Modifier.weight(1f)) { Text("Личный кабинет") }
        }
    }
    Text(
        "После оплаты доступ восстановится в течение нескольких секунд — затем нажмите «Повторить».",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(top = 8.dp),
    )
}

@Composable
private fun NoProfile(onImport: () -> Unit, onOpenUrl: (String) -> Unit) {
    Spacer(Modifier.height(24.dp))
    Text("Добро пожаловать", style = MaterialTheme.typography.headlineMedium)
    Text(
        "Чтобы подключиться, нужен профиль для этого устройства — QR-код, ссылка nyqorix://… или файл .nyqorix. Его выдаёт Telegram-бот ${accountLinks.botHandle} или администратор вашего VPN-сервера.",
        style = MaterialTheme.typography.bodyLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    Button(onClick = onImport, modifier = Modifier.fillMaxWidth().padding(top = 8.dp)) { Text("Добавить профиль") }
    AccountCard(
        intro = "Нет подписки? Оформите её (или пробный период) в боте ${accountLinks.botHandle} и добавьте устройство — бот пришлёт QR-код и файл .nyqorix для этого приложения.",
        onOpenUrl = onOpenUrl,
    )
    NoticeCard(
        "Что такое профиль?",
        "Это файл с адресом сервера и ключами именно для этого устройства. Он хранится зашифрованным (Android Keystore) и не попадает в резервные копии. Не пересылайте его другим людям.",
        Tone.INFO,
    )
}

@Composable
private fun ServerCard(state: TunnelState, profile: Profile, settings: Settings, onServers: () -> Unit) {
    val active = (state as? TunnelState.Connected)?.serverId
    val srv = profile.server(active ?: settings.preferredServer ?: "")
    SectionCard(title = "Сервер") {
        InfoRow("Сервер", srv?.let { s -> listOfNotNull(s.name, s.country).joinToString(" · ") } ?: "Автовыбор (${profile.servers.size})")
        InfoRow(
            "Способ подключения",
            (state as? TunnelState.Connected)?.transport?.let(::transportLabel) ?: transportLabel(settings.transportMode),
        )
        TextButton(onClick = onServers, modifier = Modifier.align(Alignment.End)) { Text("Выбрать сервер") }
    }
}

@Composable
private fun ConnectedDetails(state: TunnelState.Connected, traffic: Traffic, speed: SpeedState, onSpeedTest: (() -> Unit)?) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        StatTile("Загрузка", Format.bitrate(traffic.downBps), Modifier.weight(1f), NyqorixColors.Primary)
        StatTile("Отдача", Format.bitrate(traffic.upBps), Modifier.weight(1f), NyqorixColors.Secondary)
    }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        StatTile("Задержка", traffic.rttMs?.let { String.format(Locale.ROOT, "%.0f мс", it) } ?: "—", Modifier.weight(1f))
        StatTile("Потери", traffic.lossPct?.let { String.format(Locale.ROOT, "%.1f %%", it) } ?: "—", Modifier.weight(1f))
    }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        StatTile("Получено", Format.bytes(traffic.rxBytes), Modifier.weight(1f))
        StatTile("Отправлено", Format.bytes(traffic.txBytes), Modifier.weight(1f))
    }
    SectionCard {
        SpeedGraph(traffic.history)
    }
    SectionCard(title = "Адреса") {
        InfoRow("Адрес в туннеле", state.tunnelAddress ?: "—", mono = true)
        InfoRow("Внешний IP (сервер)", state.publicIp ?: "—", mono = true)
        state.mtu?.let { InfoRow("MTU", it.toString()) }
        Text(
            "Сайты видят внешний IP сервера, а не ваш. Задержка и потери измеряются внутри туннеля каждые 10 с.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 6.dp),
        )
    }
    SectionCard(title = "Проверка скорости") {
        when (speed) {
            SpeedState.Running -> Text("Измеряем… (до 20 МБ в каждую сторону)", style = MaterialTheme.typography.bodyMedium)
            is SpeedState.Done -> {
                val r = speed.result
                if (r.error != null) {
                    Text("Не удалось: ${r.error}", color = NyqorixColors.Error, style = MaterialTheme.typography.bodyMedium)
                } else {
                    InfoRow("Загрузка", r.downMbit?.let { String.format(Locale.ROOT, "%.1f Мбит/с", it) } ?: "—")
                    InfoRow("Отдача", r.upMbit?.let { String.format(Locale.ROOT, "%.1f Мбит/с", it) } ?: "—")
                }
            }
            SpeedState.Idle -> Text(
                "Передаёт тестовые данные до VPN-сервера и обратно. Показывает скорость туннеля до сервера, а не до конкретных сайтов.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (onSpeedTest != null) {
            OutlinedButton(onClick = onSpeedTest, enabled = speed != SpeedState.Running, modifier = Modifier.padding(top = 8.dp)) {
                Text("Измерить")
            }
        } else {
            Text(
                "Доступно при подключении через WireGuard к серверу с включённым тестом скорости.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(top = 6.dp),
            )
        }
    }
}
