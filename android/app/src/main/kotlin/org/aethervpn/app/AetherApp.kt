package org.aethervpn.app

import android.app.Application
import com.wireguard.android.backend.GoBackend
import org.aethervpn.app.data.ProfileStore
import org.aethervpn.app.data.SettingsStore
import org.aethervpn.app.log.AppLog
import org.aethervpn.app.vpn.NetworkMonitor
import org.aethervpn.app.vpn.TunnelManager

/** Holds the app-wide singletons (manual dependency injection). */
class AetherApp : Application() {
    lateinit var log: AppLog
        private set
    lateinit var profiles: ProfileStore
        private set
    lateinit var settings: SettingsStore
        private set
    lateinit var network: NetworkMonitor
        private set
    lateinit var tunnel: TunnelManager
        private set

    override fun onCreate() {
        super.onCreate()
        log = AppLog()
        profiles = ProfileStore(this)
        settings = SettingsStore(this)
        network = NetworkMonitor(this, log)
        tunnel = TunnelManager(this, log, profiles, settings, network)
        // Always-on VPN started by the system: connect with the saved profile.
        GoBackend.setAlwaysOnCallback { tunnel.connect(reason = "always-on") }
        log.i("${BuildConfig.PRODUCT_NAME} ${BuildConfig.VERSION_NAME} started (AVP revision ${BuildConfig.AVP_REVISION})")
    }
}
