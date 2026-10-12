package com.nyqorix.app

import android.app.Application
import com.nyqorix.app.data.ProfileStore
import com.nyqorix.app.data.SettingsStore
import com.nyqorix.app.log.AppLog
import com.nyqorix.app.vpn.NetworkMonitor
import com.nyqorix.app.vpn.TunnelManager
import com.wireguard.android.backend.GoBackend

/** Holds the app-wide singletons (manual dependency injection). */
class NyqorixApp : Application() {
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
        log.i("${BuildConfig.PRODUCT_NAME} ${BuildConfig.VERSION_NAME} started (NQX revision ${BuildConfig.NQX_REVISION})")
    }
}
