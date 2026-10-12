package org.aethervpn.app.vpn

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import org.aethervpn.app.log.AppLog

/**
 * Tracks the physical (non-VPN) networks with internet access. While our VPN
 * is up the default network is the VPN itself, so the request explicitly
 * excludes VPNs to see Wi-Fi ↔ mobile switches underneath it.
 */
class NetworkMonitor(context: Context, private val log: AppLog) {
    private val cm = context.getSystemService(ConnectivityManager::class.java)
    private val networks = linkedMapOf<Network, NetworkCapabilities?>()

    private val _available = MutableStateFlow(false)
    val available: StateFlow<Boolean> = _available.asStateFlow()

    /** Emits the network that became the preferred physical network. */
    private val _changes = MutableSharedFlow<Network?>(extraBufferCapacity = 8)
    val changes: SharedFlow<Network?> = _changes.asSharedFlow()

    @Volatile
    var current: Network? = null
        private set

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = update()
        override fun onLost(network: Network) {
            synchronized(networks) { networks.remove(network) }
            update()
        }
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            synchronized(networks) { networks[network] = caps }
            update()
        }
    }

    init {
        val req = NetworkRequest.Builder()
            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        cm.registerNetworkCallback(req, callback)
    }

    private fun update() {
        val best = synchronized(networks) {
            // Prefer validated networks; among them, unmetered (Wi-Fi) first.
            networks.entries
                .filter { it.value?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true }
                .sortedByDescending { if (it.value?.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) == true) 1 else 0 }
                .firstOrNull()?.key
        }
        val was = current
        current = best
        _available.value = best != null
        if (best != was) {
            log.i(if (best == null) "network: no validated network" else "network: switched to ${describe(best)}")
            _changes.tryEmit(best)
        }
    }

    fun describe(n: Network): String {
        val c = synchronized(networks) { networks[n] } ?: return "network"
        return when {
            c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "Wi-Fi"
            c.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "mobile"
            c.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "Ethernet"
            else -> "network"
        }
    }

    /** Validated internet according to the OS (used by diagnostics). */
    fun hasValidatedNetwork(): Boolean = _available.value

    suspend fun awaitAvailable() {
        available.first { it }
    }
}
