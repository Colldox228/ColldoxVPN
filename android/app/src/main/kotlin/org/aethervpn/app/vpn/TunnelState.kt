package org.aethervpn.app.vpn

import org.aethervpn.core.netadapt.FailureKind

/** What the UI shows. */
sealed interface TunnelState {
    data object Disconnected : TunnelState
    data class Connecting(val serverName: String, val transport: String, val attempt: Int) : TunnelState
    data class Connected(
        val serverId: String,
        val serverName: String,
        val transport: String,
        val tunnelAddress: String?,
        val publicIp: String?,
        val sinceMillis: Long,
        val mtu: Int?,
    ) : TunnelState
    data class Reconnecting(val reason: FailureKind?, val retryInMs: Long) : TunnelState
    data object WaitingForNetwork : TunnelState
    /** Stopped with an explanation; [permanent] = retrying will not help. */
    data class Failed(val kind: FailureKind?, val title: String, val hint: String, val permanent: Boolean) : TunnelState
}

/** One graph sample (bytes per second). */
data class RatePoint(val down: Double, val up: Double)

data class Traffic(
    val rxBytes: Long = 0,
    val txBytes: Long = 0,
    val downBps: Double = 0.0,
    val upBps: Double = 0.0,
    val rttMs: Double? = null,
    val lossPct: Double? = null,
    val history: List<RatePoint> = emptyList(),
)
