package org.aethervpn.app.data

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Non-secret user preferences. */
data class Settings(
    /** "auto" or a transport id: wireguard | avp-quic | avp-tls. */
    val transportMode: String = AUTO,
    /** Allow experimental transports (AVP) when the profile permits them. */
    val experimental: Boolean = false,
    val preferredServer: String? = null,
    /** Preferred transport in automatic mode (e.g. applied from diagnostics). */
    val preferredTransport: String? = null,
    val autoReconnect: Boolean = true,
    /** Keep local network (printers, routers) outside the tunnel. */
    val excludeLan: Boolean = false,
) {
    companion object {
        const val AUTO = "auto"
    }
}

class SettingsStore(context: Context) {
    private val prefs = context.getSharedPreferences("settings", Context.MODE_PRIVATE)
    private val _settings = MutableStateFlow(read())
    val settings: StateFlow<Settings> = _settings.asStateFlow()

    private fun read() = Settings(
        transportMode = prefs.getString("transport", Settings.AUTO) ?: Settings.AUTO,
        experimental = prefs.getBoolean("experimental", false),
        preferredServer = prefs.getString("server", null),
        preferredTransport = prefs.getString("preferred_transport", null),
        autoReconnect = prefs.getBoolean("auto_reconnect", true),
        excludeLan = prefs.getBoolean("exclude_lan", false),
    )

    fun update(f: (Settings) -> Settings) {
        val s = f(_settings.value)
        prefs.edit()
            .putString("transport", s.transportMode)
            .putBoolean("experimental", s.experimental)
            .putString("server", s.preferredServer)
            .putString("preferred_transport", s.preferredTransport)
            .putBoolean("auto_reconnect", s.autoReconnect)
            .putBoolean("exclude_lan", s.excludeLan)
            .apply()
        _settings.value = s
    }
}
