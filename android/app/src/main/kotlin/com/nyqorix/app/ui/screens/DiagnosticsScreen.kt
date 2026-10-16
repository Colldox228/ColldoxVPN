package com.nyqorix.app.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import com.nyqorix.app.ui.DiagState
import com.nyqorix.app.ui.components.NoticeCard
import com.nyqorix.app.ui.components.SectionCard
import com.nyqorix.app.ui.components.Tone
import com.nyqorix.app.ui.components.accountLinks
import com.nyqorix.app.ui.theme.NyqorixColors
import com.nyqorix.app.vpn.Diagnostics
import com.nyqorix.app.vpn.TunnelState
import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.netadapt.ProbeOutcome
import com.nyqorix.core.netadapt.Verdict
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.text.Messages
import java.text.DateFormat
import java.util.Date
import java.util.Locale

@Composable
fun DiagnosticsScreen(
    diag: DiagState,
    state: TunnelState,
    profile: Profile?,
    onRun: () -> Unit,
    onApply: (CandidateKey) -> Unit,
    onConnect: () -> Unit,
    onOpenLog: () -> Unit,
    onOpenUrl: (String) -> Unit,
) {
    var confirm by remember { mutableStateOf(false) }
    val tunnelActive = state !is TunnelState.Disconnected && state !is TunnelState.Failed

    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("Отключить VPN?") },
            text = { Text("Диагностика проверяет сеть напрямую, поэтому на время проверки VPN будет отключён. Трафик в это время идёт без VPN.") },
            confirmButton = { TextButton(onClick = { confirm = false; onRun() }) { Text("Отключить и проверить") } },
            dismissButton = { TextButton(onClick = { confirm = false }) { Text("Отмена") } },
        )
    }

    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            "Проверяет из текущей сети каждый сервер и каждый разрешённый способ подключения и объясняет результат.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        val running = diag is DiagState.Running
        Button(
            onClick = { if (tunnelActive) confirm = true else onRun() },
            enabled = profile != null && !running,
            modifier = Modifier.fillMaxWidth(),
        ) { Text(if (diag is DiagState.Done) "Проверить снова" else "Запустить диагностику") }

        when (diag) {
            DiagState.Idle -> if (profile == null) NoticeCard("Нет профиля", "Сначала добавьте профиль.", Tone.INFO)
            is DiagState.Running -> Row(verticalAlignment = Alignment.CenterVertically) {
                CircularProgressIndicator(Modifier.size(22.dp), strokeWidth = 2.dp)
                Text("Проверка: ${diag.step}", modifier = Modifier.padding(start = 12.dp))
            }
            is DiagState.Error -> NoticeCard("Ошибка", diag.message, Tone.ERROR)
            is DiagState.Done -> Result(diag, profile, onApply, onConnect, onOpenLog, onOpenUrl)
        }

        NoticeCard(
            "Об ограничениях",
            "Приложение не маскирует трафик и не обходит защиту чужих сетей. Если сеть пропускает только разрешённые ей сервисы (белые списки) или блокирует VPN, диагностика честно покажет это — в такой сети VPN может не работать. При включённой системной блокировке соединений без VPN проверки могут не пройти.",
            Tone.INFO,
        )
    }
}

@Composable
private fun Result(
    done: DiagState.Done,
    profile: Profile?,
    onApply: (CandidateKey) -> Unit,
    onConnect: () -> Unit,
    onOpenLog: () -> Unit,
    onOpenUrl: (String) -> Unit,
) {
    val d = done.report.diagnosis
    val tone = when (d.verdict) {
        Verdict.OK -> Tone.INFO
        Verdict.PARTIALLY_BLOCKED, Verdict.UDP_BLOCKED, Verdict.SERVER_BUSY -> Tone.WARNING
        else -> Tone.ERROR
    }
    val time = DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(done.atMillis))
    NoticeCard("Результат ($time)", Messages.verdict(d.verdict), tone) {
        if (d.verdict == Verdict.SUBSCRIPTION_INACTIVE) {
            Button(onClick = { onOpenUrl(accountLinks.botUrl) }, modifier = Modifier.padding(top = 10.dp)) { Text("Продлить в Telegram") }
        }
        val rec = d.recommendation
        if (rec != null) {
            val name = profile?.server(rec.serverId)?.name ?: rec.serverId
            Text(
                "Рекомендуется: $name · ${transportLabel(rec.transport)}" +
                    if (rec.isExperimental) "\nЭто экспериментальный протокол без независимого аудита; при выборе он будет включён в настройках." else "",
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.padding(top = 8.dp),
            )
            Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = { onApply(rec); onConnect() }) { Text("Использовать и подключить") }
            }
        }
    }
    SectionCard(title = "Подробно") {
        done.report.entries.forEach { e -> EntryRow(e) }
        done.report.skipped.forEach { s ->
            ResultLine(s, "не проверено: NQX не входит в эту сборку", NyqorixColors.TextSecondary)
        }
        if (done.report.entries.isEmpty() && done.report.skipped.isEmpty()) {
            Text("Нет проверок.", style = MaterialTheme.typography.bodyMedium)
        }
    }
    OutlinedButton(onClick = onOpenLog) { Text("Открыть журнал") }
}

@Composable
private fun EntryRow(e: Diagnostics.Entry) {
    val who = "${e.serverName} · ${transportLabel(e.key.transport)}"
    when (val o = e.outcome) {
        is ProbeOutcome.Ok -> ResultLine(who, String.format(Locale.ROOT, "работает, %.0f мс", o.rttMs), NyqorixColors.Primary)
        is ProbeOutcome.Failed -> ResultLine(who, Messages.failure(o.kind).first, NyqorixColors.Error)
        ProbeOutcome.NotAllowed -> ResultLine(who, "не разрешено профилем или выключено", NyqorixColors.TextSecondary)
    }
}

@Composable
private fun ResultLine(who: String, what: String, color: Color) {
    Column(Modifier.fillMaxWidth().padding(vertical = 5.dp)) {
        Text(who, style = MaterialTheme.typography.bodyMedium)
        Text(what, style = MaterialTheme.typography.bodySmall, color = color)
    }
}
