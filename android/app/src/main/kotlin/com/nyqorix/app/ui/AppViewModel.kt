package com.nyqorix.app.ui

import android.app.Application
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.nyqorix.app.NyqorixApp
import com.nyqorix.app.data.ProfileFileReader
import com.nyqorix.app.data.Settings
import com.nyqorix.app.vpn.Diagnostics
import com.nyqorix.app.vpn.SpeedTest
import com.nyqorix.app.vpn.TunnelState
import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.ProfileException
import com.nyqorix.core.profile.ProfileFiles
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

sealed interface DiagState {
    data object Idle : DiagState
    data class Running(val step: String) : DiagState
    data class Done(val report: Diagnostics.Report, val atMillis: Long) : DiagState
    data class Error(val message: String) : DiagState
}

sealed interface SpeedState {
    data object Idle : SpeedState
    data object Running : SpeedState
    data class Done(val result: SpeedTest.Result) : SpeedState
}

/** Outcome of a profile import, shown on the import screen. */
sealed interface ImportResult {
    data class Ok(val profile: Profile, val replaced: Boolean) : ImportResult
    data class Invalid(val reason: String) : ImportResult
}

class AppViewModel(app: Application) : AndroidViewModel(app) {
    private val a = app as NyqorixApp

    val state: StateFlow<TunnelState> = a.tunnel.state
    val traffic = a.tunnel.traffic
    val profile: StateFlow<Profile?> = a.profiles.profile
    val settings: StateFlow<Settings> = a.settings.settings
    val logLines = a.log.lines
    val networkAvailable = a.network.available

    private val _diag = MutableStateFlow<DiagState>(DiagState.Idle)
    val diag: StateFlow<DiagState> = _diag.asStateFlow()
    private val _speed = MutableStateFlow<SpeedState>(SpeedState.Idle)
    val speed: StateFlow<SpeedState> = _speed.asStateFlow()

    /** A profile link received via deep link, waiting for the user's confirmation. */
    private val _pendingImport = MutableStateFlow<String?>(null)
    val pendingImport: StateFlow<String?> = _pendingImport.asStateFlow()

    private val diagnostics = Diagnostics(a.log, a.network, a.tunnel)
    private var diagJob: Job? = null

    fun backendAvailable(transport: String) = a.tunnel.backendAvailable(transport)

    /** Call only after the VPN permission was granted (VpnService.prepare). */
    fun connect() = a.tunnel.connect(reason = "user")

    fun disconnect() = a.tunnel.disconnect(reason = "user")

    /** Applies a changed server/transport choice to an active connection. */
    fun reconnect() {
        viewModelScope.launch {
            a.tunnel.disconnect(reason = "selection changed")
            withTimeoutOrNull(5_000) { state.first { it is TunnelState.Disconnected } }
            a.tunnel.connect(reason = "selection changed")
        }
    }

    /** Short message for the snackbar. */
    private val _message = MutableStateFlow<String?>(null)
    val message: StateFlow<String?> = _message.asStateFlow()

    fun notify(text: String) {
        _message.value = text
    }

    fun messageShown() {
        _message.value = null
    }

    fun vpnPermissionDenied() {
        a.log.w("VPN permission denied by the user")
        notify("Без разрешения Android на VPN подключение невозможно.")
    }

    fun updateSettings(f: (Settings) -> Settings) = a.settings.update(f)

    fun offerImport(text: String) {
        _pendingImport.value = text
    }

    /**
     * A .nyqorix file opened from another app (Telegram, a file manager): read
     * it (size-limited) and ask for confirmation exactly like a profile link.
     */
    fun offerImportFile(uri: Uri) {
        val resolver = a.contentResolver
        viewModelScope.launch {
            val name = withContext(Dispatchers.IO) { ProfileFileReader.displayName(resolver, uri) }
            ProfileFiles.rejectReason(name)?.let { reason ->
                notify("Файл не принят: $reason")
                return@launch
            }
            val text = withContext(Dispatchers.IO) { ProfileFileReader.read(resolver, uri) }
            if (text.isNullOrBlank()) {
                a.log.w("profile file from another app could not be read")
                notify("Файл профиля не прочитан или слишком большой.")
            } else {
                _pendingImport.value = text
            }
        }
    }

    fun dismissImport() {
        _pendingImport.value = null
    }

    /** Parses and stores a profile (link, JSON or file contents). Secrets never reach the log. */
    fun importProfile(text: String): ImportResult {
        _pendingImport.value = null
        val p = try {
            Profile.parse(text)
        } catch (e: ProfileException) {
            a.log.w("profile import rejected: ${e.message}")
            return ImportResult.Invalid(e.message ?: "неверный профиль")
        }
        val replaced = profile.value != null
        val wasActive = state.value !is TunnelState.Disconnected && state.value !is TunnelState.Failed
        if (wasActive) a.tunnel.disconnect(reason = "profile replaced")
        return try {
            a.profiles.save(p)
            // A server chosen for the old profile may not exist in the new one.
            a.settings.update { s ->
                s.copy(
                    preferredServer = s.preferredServer?.takeIf { p.server(it) != null },
                    preferredTransport = null,
                )
            }
            a.log.i("profile imported: ${p.servers.size} server(s), device ${p.deviceName}")
            ImportResult.Ok(p, replaced)
        } catch (e: Exception) {
            a.log.e("could not store profile", e)
            ImportResult.Invalid("не удалось сохранить профиль в защищённом хранилище: ${e.message}")
        }
    }

    fun deleteProfile() {
        a.tunnel.disconnect(reason = "profile deleted")
        a.profiles.delete()
        a.settings.update { it.copy(preferredServer = null, preferredTransport = null) }
        _diag.value = DiagState.Idle
        a.log.i("profile deleted")
    }

    fun selectServer(id: String?) = a.settings.update { it.copy(preferredServer = id) }

    /**
     * Diagnostics probe the physical network, so the tunnel is stopped first
     * (the UI warns the user before calling this).
     */
    fun runDiagnostics() {
        if (diagJob?.isActive == true) return
        val p = profile.value ?: run {
            _diag.value = DiagState.Error("Сначала добавьте профиль.")
            return
        }
        diagJob = viewModelScope.launch {
            _diag.value = DiagState.Running("Подготовка")
            if (state.value !is TunnelState.Disconnected && state.value !is TunnelState.Failed) {
                a.tunnel.disconnect(reason = "diagnostics")
                withTimeoutOrNull(5_000) { state.first { it is TunnelState.Disconnected } }
            }
            _diag.value = try {
                val r = diagnostics.run(p, settings.value) { step -> _diag.value = DiagState.Running(step) }
                DiagState.Done(r, System.currentTimeMillis())
            } catch (e: Exception) {
                a.log.e("diagnostics failed", e)
                DiagState.Error("Диагностика не завершилась: ${e.message}")
            }
        }
    }

    /** Prefer the transport diagnostics found best; automatic fallback stays on. */
    fun applyRecommendation(key: CandidateKey) {
        a.settings.update {
            it.copy(
                preferredServer = key.serverId,
                preferredTransport = key.transport,
                transportMode = Settings.AUTO,
                experimental = it.experimental || key.isExperimental,
            )
        }
        a.log.i("applied recommendation ${key.serverId}/${key.transport}")
    }

    fun runSpeedTest(gateway: String) {
        if (_speed.value == SpeedState.Running) return
        _speed.value = SpeedState.Running
        viewModelScope.launch {
            val r = SpeedTest.run(gateway)
            a.log.i("speed test: down=${r.downMbit} up=${r.upMbit} Mbit/s ${r.error ?: ""}")
            _speed.value = SpeedState.Done(r)
        }
    }

    fun clearLog() = a.log.clear()

    /** Gateway (server tunnel address) for in-tunnel tests, when connected via WireGuard. */
    fun gatewayFor(serverId: String): String? = profile.value?.server(serverId)?.wg?.gateway
}
