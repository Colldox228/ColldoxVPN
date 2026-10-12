package org.aethervpn.app.ui.screens

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import org.aethervpn.app.data.Settings
import org.aethervpn.app.ui.components.CardShape
import org.aethervpn.app.ui.components.NoticeCard
import org.aethervpn.app.ui.components.Tone
import org.aethervpn.app.ui.theme.AetherColors
import org.aethervpn.app.ui.theme.MonoStyle
import org.aethervpn.app.vpn.TunnelState
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.profile.ServerEntry

@Composable
fun ServersScreen(
    profile: Profile?,
    settings: Settings,
    state: TunnelState,
    onSelect: (String?) -> Unit,
    onReconnect: () -> Unit,
    onImport: () -> Unit,
) {
    if (profile == null) {
        Column(Modifier.fillMaxSize().padding(16.dp)) {
            NoticeCard("Нет профиля", "Добавьте профиль, чтобы увидеть список серверов.", Tone.INFO)
            androidx.compose.material3.Button(onClick = onImport, modifier = Modifier.padding(top = 12.dp)) { Text("Добавить профиль") }
        }
        return
    }
    val connectedTo = (state as? TunnelState.Connected)?.serverId
    val pendingChange = connectedTo != null && settings.preferredServer != null && settings.preferredServer != connectedTo
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Text(
                "Профиль «${profile.provider}» · ${profile.servers.size} серв.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        if (pendingChange) {
            item {
                NoticeCard("Сервер изменён", "Выбор применится после переподключения.", Tone.INFO) {
                    androidx.compose.material3.Button(onClick = onReconnect, modifier = Modifier.padding(top = 8.dp)) { Text("Переподключить") }
                }
            }
        }
        item {
            ServerRow(
                title = "Автоматически",
                subtitle = "Приложение выберет сервер и способ подключения по измерениям (доступность, задержка, потери).",
                selected = settings.preferredServer == null,
                connected = false,
                badges = emptyList(),
                onClick = { onSelect(null) },
            )
        }
        items(profile.servers, key = { it.id }) { srv ->
            ServerRow(
                title = listOfNotNull(srv.name, srv.country).joinToString(" · "),
                subtitle = srv.host,
                selected = settings.preferredServer == srv.id,
                connected = srv.id == connectedTo,
                badges = badges(profile, srv, settings),
                onClick = { onSelect(srv.id) },
            )
        }
    }
}

private fun badges(profile: Profile, srv: ServerEntry, settings: Settings): List<Pair<String, Boolean>> {
    val allowed = profile.transportsFor(srv, settings.experimental).map { it.id }.toSet()
    return buildList {
        if (srv.wg != null) add("WireGuard" to ("wireguard" in allowed))
        if (srv.avp?.quicPort != null) add("AVP/QUIC" to ("avp-quic" in allowed))
        if (srv.avp?.tlsPort != null) add("AVP/TLS" to ("avp-tls" in allowed))
    }
}

@Composable
private fun ServerRow(
    title: String,
    subtitle: String,
    selected: Boolean,
    connected: Boolean,
    badges: List<Pair<String, Boolean>>,
    onClick: () -> Unit,
) {
    Card(
        Modifier.fillMaxWidth().clickable(onClick = onClick),
        shape = CardShape,
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surface),
        border = BorderStroke(1.dp, if (selected) AetherColors.Primary.copy(alpha = 0.7f) else MaterialTheme.colorScheme.outline.copy(alpha = 0.6f)),
    ) {
        Row(Modifier.padding(12.dp), verticalAlignment = Alignment.CenterVertically) {
            RadioButton(selected = selected, onClick = onClick)
            Column(Modifier.weight(1f).padding(start = 4.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(title, style = MaterialTheme.typography.titleMedium)
                    if (connected) {
                        Text("  ● подключено", style = MaterialTheme.typography.labelMedium, color = AetherColors.Primary)
                    }
                }
                Text(subtitle, style = if (badges.isEmpty()) MaterialTheme.typography.bodySmall else MonoStyle, color = MaterialTheme.colorScheme.onSurfaceVariant)
                if (badges.isNotEmpty()) {
                    Row(Modifier.padding(top = 6.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        badges.forEach { (name, enabled) -> Badge(name, enabled) }
                    }
                }
            }
        }
    }
}

@Composable
private fun Badge(text: String, enabled: Boolean) {
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = if (enabled) AetherColors.Secondary.copy(alpha = 0.18f) else MaterialTheme.colorScheme.surfaceVariant,
    ) {
        Text(
            text,
            style = MaterialTheme.typography.labelSmall,
            color = if (enabled) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f),
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
        )
    }
}
