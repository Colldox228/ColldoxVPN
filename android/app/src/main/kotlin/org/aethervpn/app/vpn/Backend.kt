package org.aethervpn.app.vpn

import android.net.Network
import org.aethervpn.app.data.Settings
import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.profile.ServerEntry

data class ConnectRequest(val profile: Profile, val server: ServerEntry, val settings: Settings)

sealed interface ConnectOutcome {
    data class Up(val tunnelAddress: String?, val mtu: Int?, val gateway: String?, val publicIp: String?) : ConnectOutcome
    data class Failed(val kind: FailureKind, val detail: String, val retryAfterMs: Long? = null) : ConnectOutcome
}

/** Live status of an established tunnel. */
data class BackendStatus(
    val rxBytes: Long,
    val txBytes: Long,
    /** null = unknown; false = the backend knows the session is dead. */
    val alive: Boolean?,
    val endReason: FailureKind? = null,
    val rttMs: Double? = null,
    /** Cumulative outer-transport packets sent / lost (AVP/QUIC), if known. */
    val sentPackets: Long = 0,
    val lostPackets: Long = 0,
)

/** A transport implementation (WireGuard or AVP). */
interface Backend {
    val transport: String
    val available: Boolean
    suspend fun connect(req: ConnectRequest): ConnectOutcome
    suspend fun disconnect()
    suspend fun status(): BackendStatus?
    /** The physical network changed underneath an established tunnel. */
    fun onNetworkChanged(network: Network?) {}
}
