package org.aethervpn.app.vpn

import android.content.Context
import android.os.SystemClock
import com.wireguard.android.backend.BackendException
import com.wireguard.android.backend.GoBackend
import com.wireguard.android.backend.Tunnel
import com.wireguard.config.Config
import com.wireguard.config.InetNetwork
import com.wireguard.config.Interface
import com.wireguard.config.Peer
import com.wireguard.crypto.Key
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import org.aethervpn.app.log.AppLog
import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.profile.ServerEntry
import java.net.InetAddress

/**
 * Stable transport: WireGuard through the official `com.wireguard.android:tunnel`
 * library (wireguard-go inside GoBackend's own VpnService).
 */
class WireGuardBackend(context: Context, private val log: AppLog) : Backend {
    override val transport = "wireguard"
    override val available = true

    private val appContext = context.applicationContext
    private val backend: GoBackend by lazy { GoBackend(appContext) }
    private val tunnel = object : Tunnel {
        override fun getName() = "aether"
        override fun onStateChange(newState: Tunnel.State) {}
    }
    private var peerKey: Key? = null

    override suspend fun connect(req: ConnectRequest): ConnectOutcome = withContext(Dispatchers.IO) {
        val wg = req.server.wg ?: return@withContext ConnectOutcome.Failed(FailureKind.POLICY_DENIED, "server has no WireGuard endpoint")
        val config = try {
            buildConfig(req.profile, req.server, req.profile.wgPrivateKey, allowed(req), withDns = true, keepalive = 25)
        } catch (e: Exception) {
            return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "invalid WireGuard configuration: ${e.message}")
        }
        try {
            backend.setState(tunnel, Tunnel.State.UP, config)
        } catch (e: BackendException) {
            return@withContext ConnectOutcome.Failed(mapReason(e.reason), "WireGuard: ${e.reason}")
        } catch (e: Exception) {
            return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "WireGuard: ${e.message}")
        }
        val key = Key.fromBase64(wg.publicKey)
        peerKey = key
        // WireGuard is silent until a handshake completes; wait for one.
        val start = SystemClock.elapsedRealtime()
        while (SystemClock.elapsedRealtime() - start < HANDSHAKE_TIMEOUT_MS) {
            val hs = runCatching { backend.getStatistics(tunnel).peer(key)?.latestHandshakeEpochMillis() ?: 0L }.getOrDefault(0L)
            if (hs > 0) {
                log.i("WireGuard handshake with ${req.server.name} after ${SystemClock.elapsedRealtime() - start} ms")
                return@withContext ConnectOutcome.Up(
                    tunnelAddress = wg.ipv4 ?: wg.ipv6,
                    mtu = wg.mtu,
                    gateway = wg.gateway,
                    publicIp = req.server.egressIps.firstOrNull(),
                )
            }
            delay(200)
        }
        runCatching { backend.setState(tunnel, Tunnel.State.DOWN, null) }
        ConnectOutcome.Failed(FailureKind.TIMEOUT, "no WireGuard handshake within ${HANDSHAKE_TIMEOUT_MS / 1000} s")
    }

    override suspend fun disconnect() {
        withContext(Dispatchers.IO) {
            runCatching { backend.setState(tunnel, Tunnel.State.DOWN, null) }
        }
        peerKey = null
    }

    override suspend fun status(): BackendStatus? = withContext(Dispatchers.IO) {
        val key = peerKey ?: return@withContext null
        val st = runCatching { backend.getStatistics(tunnel) }.getOrNull() ?: return@withContext null
        val hs = st.peer(key)?.latestHandshakeEpochMillis() ?: 0L
        // WireGuard re-handshakes at least every 2 minutes while in use
        // (persistent keepalive keeps it in use); 3 minutes without one = dead.
        val alive = hs > 0 && System.currentTimeMillis() - hs < 180_000
        BackendStatus(st.totalRx(), st.totalTx(), alive)
    }

    /**
     * Diagnostics: a real WireGuard handshake using the profile's probe key
     * (its server peer has no allowed IPs). Briefly brings up a VPN that routes
     * nothing but the server's tunnel address. Must not run while connected.
     */
    suspend fun probe(profile: Profile, server: ServerEntry): Result<Double> = withContext(Dispatchers.IO) {
        val wg = server.wg ?: return@withContext Result.failure(IllegalStateException("no WireGuard endpoint"))
        val probeKey = profile.wgProbeKey ?: return@withContext Result.failure(IllegalStateException("profile has no probe key"))
        val route = listOf("${wg.gateway ?: "192.0.2.1"}/32")
        val config = buildConfig(profile, server, probeKey, route, withDns = false, keepalive = 1)
        val start = SystemClock.elapsedRealtime()
        try {
            backend.setState(tunnel, Tunnel.State.UP, config)
            val key = Key.fromBase64(wg.publicKey)
            while (SystemClock.elapsedRealtime() - start < PROBE_TIMEOUT_MS) {
                val hs = backend.getStatistics(tunnel).peer(key)?.latestHandshakeEpochMillis() ?: 0L
                if (hs > 0) return@withContext Result.success((SystemClock.elapsedRealtime() - start).toDouble())
                delay(100)
            }
            Result.failure(ProbeTimeout())
        } catch (e: BackendException) {
            Result.failure(e)
        } finally {
            runCatching { backend.setState(tunnel, Tunnel.State.DOWN, null) }
        }
    }

    class ProbeTimeout : Exception("no handshake")

    private fun allowed(req: ConnectRequest): List<String> {
        if (!req.settings.excludeLan) return listOf("0.0.0.0/0", "::/0")
        // Everything except private/link-local IPv4, plus the server's tunnel
        // address and any private DNS server, so they still use the tunnel.
        val extra = listOfNotNull(req.server.wg?.gateway?.let { "$it/32" }) +
            req.profile.dns.filter { it.contains('.') && isPrivateV4(it) }.map { "$it/32" }
        return PUBLIC_V4 + extra + "::/0"
    }

    private fun buildConfig(
        profile: Profile,
        server: ServerEntry,
        privateKey: String,
        allowedIps: List<String>,
        withDns: Boolean,
        keepalive: Int,
    ): Config {
        val wg = requireNotNull(server.wg)
        val iface = Interface.Builder().parsePrivateKey(privateKey).setMtu(wg.mtu)
        wg.ipv4?.let { iface.addAddress(InetNetwork.parse(it)) }
        wg.ipv6?.let { iface.addAddress(InetNetwork.parse(it)) }
        // DNS servers are IP literals (validated), so this performs no lookup.
        if (withDns) profile.dns.forEach { iface.addDnsServer(InetAddress.getByName(it)) }
        val host = if (server.host.contains(':')) "[${server.host}]" else server.host
        val peer = Peer.Builder()
            .parsePublicKey(wg.publicKey)
            .parsePreSharedKey(profile.wgPresharedKey)
            .parseEndpoint("$host:${wg.port}")
            .setPersistentKeepalive(keepalive)
        allowedIps.forEach { peer.addAllowedIp(InetNetwork.parse(it)) }
        return Config.Builder().setInterface(iface.build()).addPeer(peer.build()).build()
    }

    private fun mapReason(r: BackendException.Reason): FailureKind = when (r) {
        BackendException.Reason.VPN_NOT_AUTHORIZED -> FailureKind.LOCAL_ERROR
        BackendException.Reason.DNS_RESOLUTION_FAILURE -> FailureKind.DNS_FAILURE
        BackendException.Reason.UNABLE_TO_START_VPN, BackendException.Reason.TUN_CREATION_ERROR -> FailureKind.LOCAL_ERROR
        else -> FailureKind.PROTOCOL_ERROR
    }

    companion object {
        const val HANDSHAKE_TIMEOUT_MS = 10_000L
        const val PROBE_TIMEOUT_MS = 6_000L

        fun isPrivateV4(ip: String): Boolean {
            val p = ip.split('.').mapNotNull { it.toIntOrNull() }
            if (p.size != 4) return false
            return p[0] == 10 || (p[0] == 172 && p[1] in 16..31) || (p[0] == 192 && p[1] == 168) || (p[0] == 169 && p[1] == 254)
        }

        /** 0.0.0.0/0 minus 10/8, 172.16/12, 192.168/16, 169.254/16, 127/8, multicast. */
        val PUBLIC_V4 = listOf(
            "0.0.0.0/5", "8.0.0.0/7", "11.0.0.0/8", "12.0.0.0/6", "16.0.0.0/4", "32.0.0.0/3", "64.0.0.0/3",
            "96.0.0.0/4", "112.0.0.0/5", "120.0.0.0/6", "124.0.0.0/7", "126.0.0.0/8", "128.0.0.0/3",
            "160.0.0.0/5", "168.0.0.0/8", "169.0.0.0/9", "169.128.0.0/10", "169.192.0.0/11", "169.224.0.0/12",
            "169.240.0.0/13", "169.248.0.0/14", "169.252.0.0/15", "169.255.0.0/16", "170.0.0.0/7",
            "172.0.0.0/12", "172.32.0.0/11", "172.64.0.0/10", "172.128.0.0/9", "173.0.0.0/8", "174.0.0.0/7",
            "176.0.0.0/4", "192.0.0.0/9", "192.128.0.0/11", "192.160.0.0/13", "192.169.0.0/16",
            "192.170.0.0/15", "192.172.0.0/14", "192.176.0.0/12", "192.192.0.0/10", "193.0.0.0/8",
            "194.0.0.0/7", "196.0.0.0/6", "200.0.0.0/5", "208.0.0.0/4",
        )
    }
}
