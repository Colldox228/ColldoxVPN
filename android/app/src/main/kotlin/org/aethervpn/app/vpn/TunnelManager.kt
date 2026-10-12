package org.aethervpn.app.vpn

import android.content.Context
import android.os.SystemClock
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.aethervpn.app.data.ProfileStore
import org.aethervpn.app.data.Settings
import org.aethervpn.app.data.SettingsStore
import org.aethervpn.app.log.AppLog
import org.aethervpn.core.netadapt.Action
import org.aethervpn.core.netadapt.BackoffPolicy
import org.aethervpn.core.netadapt.CandidateKey
import org.aethervpn.core.netadapt.Event
import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.netadapt.Preferences
import org.aethervpn.core.netadapt.StopReason
import org.aethervpn.core.netadapt.Supervisor
import org.aethervpn.core.netadapt.classifyAuthFailure
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.text.Messages
import kotlin.random.Random

/**
 * Owns the connection lifecycle. All decisions (which server/transport, when
 * to retry, when to give up) are made by the shared [Supervisor] from
 * `:core`, the same logic as the Rust client; this class only executes them.
 */
class TunnelManager(
    context: Context,
    private val log: AppLog,
    private val profiles: ProfileStore,
    private val settings: SettingsStore,
    private val network: NetworkMonitor,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val _state = MutableStateFlow<TunnelState>(TunnelState.Disconnected)
    val state: StateFlow<TunnelState> = _state.asStateFlow()
    private val _traffic = MutableStateFlow(Traffic())
    val traffic: StateFlow<Traffic> = _traffic.asStateFlow()

    val wireguard = WireGuardBackend(context, log)
    private val backends: Map<String, Backend> = listOf(
        wireguard,
        AvpBackend(context, log, "avp-quic"),
        AvpBackend(context, log, "avp-tls"),
    ).associateBy { it.transport }

    private var loop: Job? = null
    @Volatile
    private var lastFailure: FailureKind? = null
    private val started = SystemClock.elapsedRealtime()
    private fun now() = SystemClock.elapsedRealtime() - started

    fun backendAvailable(transport: String) = backends[transport]?.available == true

    fun connect(reason: String = "user") {
        if (loop?.isActive == true) return
        log.i("connect requested ($reason)")
        loop = scope.launch { runLoop() }
    }

    fun disconnect(reason: String = "user") {
        log.i("disconnect requested ($reason)")
        val job = loop
        loop = null
        scope.launch {
            job?.cancelAndJoin()
            backends.values.forEach { runCatching { it.disconnect() } }
            _state.value = TunnelState.Disconnected
            _traffic.value = Traffic()
        }
    }

    private fun candidates(p: Profile, s: Settings): List<CandidateKey> =
        p.servers.flatMap { srv ->
            p.transportsFor(srv, s.experimental)
                .filter { backendAvailable(it.id) }
                .map { CandidateKey(srv.id, it.id) }
        }

    private suspend fun runLoop() {
        val profile = profiles.profile.value
        if (profile == null) {
            _state.value = TunnelState.Failed(null, "Нет профиля", "Добавьте профиль: отсканируйте QR-код или вставьте ссылку.", permanent = true)
            return
        }
        val s = settings.settings.value
        val list = candidates(profile, s)
        if (list.isEmpty()) {
            _state.value = TunnelState.Failed(
                FailureKind.POLICY_DENIED,
                "Нет доступных способов подключения",
                "Профиль не разрешает транспорты, доступные в этой сборке. Проверьте настройки или обратитесь к администратору.",
                permanent = true,
            )
            return
        }
        val manual = s.transportMode.takeIf { it != Settings.AUTO }
        val sup = Supervisor(
            list,
            if (s.autoReconnect) BackoffPolicy() else BackoffPolicy(maxAttempts = 0),
            Preferences(preferredServer = s.preferredServer, preferredTransport = manual ?: s.preferredTransport),
            manualTransport = manual,
        )
        var attempt = 0
        lastFailure = null
        var action = sup.handle(Event.Start, now(), Random.nextDouble())
        try {
            while (true) {
                action = when (val a = action) {
                    is Action.Connect -> {
                        attempt++
                        session(profile, s, sup, a.key, attempt)
                    }
                    is Action.Wait -> {
                        _state.value = TunnelState.Reconnecting(lastFailure, a.ms)
                        // A network change cuts the wait short.
                        withTimeoutOrNull(a.ms) { network.changes.first() }
                        sup.handle(Event.Tick, now(), Random.nextDouble())
                    }
                    Action.WaitForNetwork -> {
                        _state.value = TunnelState.WaitingForNetwork
                        network.awaitAvailable()
                        sup.handle(Event.NetworkChanged(true), now(), Random.nextDouble())
                    }
                    Action.Stay -> {
                        // Not connected and nothing to do: wait for a network change.
                        network.changes.first()
                        sup.handle(Event.NetworkChanged(network.available.value), now(), Random.nextDouble())
                    }
                    is Action.Stop -> {
                        _state.value = stopState(a.reason)
                        return
                    }
                }
            }
        } finally {
            backends.values.forEach { runCatching { it.disconnect() } }
        }
    }

    private fun stopState(r: StopReason): TunnelState = when (r) {
        StopReason.UserRequested -> TunnelState.Disconnected
        is StopReason.Permanent -> failed(r.kind, permanent = true)
        is StopReason.GaveUp -> {
            val (t, h) = r.last?.let { Messages.failure(it) } ?: ("Не удалось подключиться" to "")
            TunnelState.Failed(r.last, t, "$h\nПопытки остановлены, чтобы не тратить батарею. Повторим автоматически при смене сети или нажмите «Подключить».", permanent = false)
        }
        is StopReason.NoCandidates -> failed(r.last, permanent = true)
    }

    private fun failed(kind: FailureKind?, permanent: Boolean): TunnelState {
        val (t, h) = kind?.let { Messages.failure(it) } ?: ("Нет доступных серверов" to "Запустите диагностику.")
        return TunnelState.Failed(kind, t, h, permanent)
    }

    /** One connection attempt and, if it succeeds, the monitored session. */
    private suspend fun session(profile: Profile, s: Settings, sup: Supervisor, key: CandidateKey, attempt: Int): Action {
        val server = profile.server(key.serverId) ?: return sup.handle(Event.ConnectFailed(key, FailureKind.LOCAL_ERROR), now(), Random.nextDouble())
        val backend = backends.getValue(key.transport)
        // Only one tunnel at a time.
        backends.values.filter { it !== backend }.forEach { runCatching { it.disconnect() } }
        _state.value = TunnelState.Connecting(server.name, key.transport, attempt)
        log.i("connecting to ${server.name} via ${key.transport} (attempt $attempt)")
        when (val out = backend.connect(ConnectRequest(profile, server, s))) {
            is ConnectOutcome.Failed -> {
                val kind = classifyAuthFailure(out.kind, profile.issuedAt, System.currentTimeMillis() / 1000)
                val retryAfter = out.retryAfterMs ?: if (kind == FailureKind.PROVISIONING) 3_000L else null
                log.w("connection to ${server.name} via ${key.transport} failed: $kind — ${out.detail}")
                lastFailure = kind
                return sup.handle(Event.ConnectFailed(key, kind, retryAfter), now(), Random.nextDouble())
            }
            is ConnectOutcome.Up -> {
                var action = sup.handle(Event.Connected(key, null), now(), Random.nextDouble())
                val since = System.currentTimeMillis()
                _state.value = TunnelState.Connected(key.serverId, server.name, key.transport, out.tunnelAddress, out.publicIp, since, out.mtu)
                log.i("connected to ${server.name} via ${key.transport}")
                val end = monitor(backend, key, sup, out.gateway)
                val secs = (System.currentTimeMillis() - since) / 1000.0
                if (end is MonitorEnd.Switch) {
                    log.i("switching to ${end.next.serverId}/${end.next.transport}: sustained loss")
                    backend.disconnect()
                    return end.next.let { Action.Connect(it) }
                }
                val kind = (end as MonitorEnd.Lost).kind
                log.w("session ended: $kind")
                lastFailure = kind
                backend.disconnect()
                action = sup.handle(Event.SessionEnded(key, kind, secs), now(), Random.nextDouble())
                return action
            }
        }
    }

    private sealed interface MonitorEnd {
        data class Lost(val kind: FailureKind) : MonitorEnd
        data class Switch(val next: CandidateKey) : MonitorEnd
    }

    /** Watches an established tunnel until it ends or a better candidate is chosen. */
    private suspend fun monitor(backend: Backend, key: CandidateKey, sup: Supervisor, gateway: String?): MonitorEnd {
        var lastRx = -1L
        var lastTx = -1L
        var lastT = SystemClock.elapsedRealtime()
        val history = ArrayDeque<RatePoint>()
        var tick = 0
        var silentProbes = 0
        var lastNet = network.current
        var lastSent = -1L
        var lastLost = 0L
        while (true) {
            delay(1_000)
            tick++
            // Physical network switched underneath the tunnel.
            val net = network.current
            if (net != lastNet) {
                lastNet = net
                if (net != null) backend.onNetworkChanged(net)
            }
            val st = backend.status() ?: return MonitorEnd.Lost(FailureKind.RESET)
            if (st.alive == false) return MonitorEnd.Lost(st.endReason ?: FailureKind.IDLE_TIMEOUT)
            val t = SystemClock.elapsedRealtime()
            val dt = ((t - lastT) / 1000.0).coerceAtLeast(0.001)
            val down = if (lastRx >= 0) ((st.rxBytes - lastRx).coerceAtLeast(0) / dt) else 0.0
            val up = if (lastTx >= 0) ((st.txBytes - lastTx).coerceAtLeast(0) / dt) else 0.0
            lastRx = st.rxBytes
            lastTx = st.txBytes
            lastT = t
            history.addLast(RatePoint(down, up))
            while (history.size > 60) history.removeFirst()
            _traffic.value = _traffic.value.copy(
                rxBytes = st.rxBytes,
                txBytes = st.txBytes,
                downBps = down * 8,
                upBps = up * 8,
                rttMs = st.rttMs ?: _traffic.value.rttMs,
                history = history.toList(),
            )
            // Every 10 s: in-tunnel echo measures RTT and loss (data plane).
            if (tick % 10 == 0 && gateway != null && network.available.value) {
                val m = Echo.measure(gateway, count = 5)
                _traffic.value = _traffic.value.copy(rttMs = m.rttMs ?: _traffic.value.rttMs, lossPct = m.lossRatio * 100)
                silentProbes = if (m.lossRatio >= 1.0 && down == 0.0) silentProbes + 1 else 0
                // ~30 s without any answer while the phone has internet: the tunnel is dead.
                if (silentProbes >= 3) return MonitorEnd.Lost(FailureKind.IDLE_TIMEOUT)
                val a = sup.handle(Event.Measurement(key, m.rttMs, m.lossRatio), now(), Random.nextDouble())
                if (a is Action.Connect && a.key != key) return MonitorEnd.Switch(a.key)
            } else if (tick % 10 == 0 && gateway == null && st.sentPackets > 0) {
                // AVP/QUIC: loss of the outer QUIC packets over the last 10 s
                // (QUIC's own loss detection), RTT from QUIC. Too few packets
                // in the window means "unknown", not "no loss".
                val sent = st.sentPackets - lastSent
                val loss = if (lastSent >= 0 && sent >= 20) ((st.lostPackets - lastLost).toDouble() / sent).coerceIn(0.0, 1.0) else null
                lastSent = st.sentPackets
                lastLost = st.lostPackets
                if (loss != null) _traffic.value = _traffic.value.copy(lossPct = loss * 100)
                val a = sup.handle(Event.Measurement(key, st.rttMs, loss), now(), Random.nextDouble())
                if (a is Action.Connect && a.key != key) return MonitorEnd.Switch(a.key)
            }
        }
    }
}
