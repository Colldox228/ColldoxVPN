package org.aethervpn.app.vpn

import android.content.Context
import android.content.Intent
import android.net.Network
import android.net.VpnService
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import org.aethervpn.app.AetherApp
import org.aethervpn.app.BuildConfig
import org.aethervpn.app.log.AppLog
import org.aethervpn.core.netadapt.FailureKind

/**
 * JNI bridge to the Rust AVP implementation (`clients/android-native`).
 * Experimental: when the native library is not packaged, AVP is unavailable
 * and only WireGuard is offered.
 */
object NativeAvp {
    /** Called from native code for every socket it opens. */
    interface Callbacks {
        /** Exclude the socket from the VPN (VpnService.protect). */
        fun protectSocket(fd: Int): Boolean
    }

    val available: Boolean = try {
        System.loadLibrary("aether_android")
        true
    } catch (t: Throwable) {
        false
    }

    @JvmStatic external fun start(configJson: String, callbacks: Callbacks): Long
    @JvmStatic external fun status(handle: Long): String
    @JvmStatic external fun attachTun(handle: Long, fd: Int): Boolean
    @JvmStatic external fun rebind(handle: Long): Boolean
    @JvmStatic external fun stop(handle: Long)
    @JvmStatic external fun probe(configJson: String, callbacks: Callbacks): String
}

@Serializable
data class NativeConfig(
    val host: String,
    val port: Int,
    val binding: String,
    val pins: List<String>,
    val seed: String,
    val mtu: Int = 1380,
    val want_ipv6: Boolean = true,
    // Probe-only fields.
    val wg_port: Int? = null,
    val wg_public_key: String? = null,
    val wg_probe_key: String? = null,
    val wg_psk: String? = null,
)

@Serializable
data class NativeStatus(
    val state: String,
    val kind: String? = null,
    val detail: String? = null,
    val retry_after_ms: Long? = null,
    val ipv4: String? = null,
    val ipv6: String? = null,
    val mtu: Int? = null,
    val dns: List<String> = emptyList(),
    val egress: List<String> = emptyList(),
    /** Routes for the tunnel; empty = everything (full tunnel). */
    val routes: List<String> = emptyList(),
    val rx: Long = 0,
    val tx: Long = 0,
    val rtt_ms: Double? = null,
    val sent_packets: Long = 0,
    val lost_packets: Long = 0,
)

private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }

class AvpVpnService : VpnService(), NativeAvp.Callbacks {
    private var tun: ParcelFileDescriptor? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
    }

    override fun onDestroy() {
        instance = null
        super.onDestroy()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action != ACTION_PREPARE) {
            // Started by the system (always-on VPN).
            (application as AetherApp).tunnel.connect(reason = "always-on")
        }
        return START_NOT_STICKY
    }

    override fun onRevoke() {
        // Another VPN took over or the user revoked permission.
        (application as AetherApp).tunnel.disconnect(reason = "VPN permission revoked by the system")
        super.onRevoke()
    }

    override fun protectSocket(fd: Int): Boolean = protect(fd)

    /** Creates the TUN interface with the parameters from SERVER_HELLO. */
    fun establish(st: NativeStatus, excludeLan: Boolean): ParcelFileDescriptor? {
        val b = Builder().setSession(BuildConfig.PRODUCT_NAME).setMtu(st.mtu ?: 1280).setBlocking(false)
        fun route(r: String) {
            val (ra, rl) = r.split('/')
            b.addRoute(ra, rl.toInt())
        }
        // Server-pushed routes (split tunnel) per family; none = full tunnel.
        val pushedV4 = st.routes.filter { '.' in it }
        val pushedV6 = st.routes.filter { ':' in it }
        st.ipv4?.let { a ->
            val (addr, len) = a.split('/')
            b.addAddress(addr, len.toInt())
            when {
                pushedV4.isNotEmpty() -> pushedV4.forEach(::route)
                excludeLan -> WireGuardBackend.PUBLIC_V4.forEach(::route)
                else -> b.addRoute("0.0.0.0", 0)
            }
        }
        // A family without an address is blocked by Android, not leaked.
        st.ipv6?.let { a ->
            val (addr, len) = a.split('/')
            b.addAddress(addr, len.toInt())
            if (pushedV6.isNotEmpty()) pushedV6.forEach(::route) else b.addRoute("::", 0)
        }
        st.dns.forEach { b.addDnsServer(it) }
        return b.establish()?.also { tun = it }
    }

    fun closeTun() {
        runCatching { tun?.close() }
        tun = null
    }

    companion object {
        const val ACTION_PREPARE = "org.aethervpn.app.AVP_PREPARE"

        @Volatile
        var instance: AvpVpnService? = null

        suspend fun obtain(context: Context): AvpVpnService? {
            instance?.let { return it }
            context.startService(Intent(context, AvpVpnService::class.java).setAction(ACTION_PREPARE))
            repeat(30) {
                instance?.let { return it }
                delay(100)
            }
            return instance
        }
    }
}

/** Experimental transport: AVP over QUIC or TLS/TCP via the native library. */
class AvpBackend(
    private val context: Context,
    private val log: AppLog,
    override val transport: String,
) : Backend {
    override val available: Boolean get() = NativeAvp.available

    @Volatile
    private var handle = 0L

    override suspend fun connect(req: ConnectRequest): ConnectOutcome = withContext(Dispatchers.IO) {
        if (!NativeAvp.available) {
            return@withContext ConnectOutcome.Failed(FailureKind.POLICY_DENIED, "AVP is not included in this build")
        }
        val avp = req.server.avp ?: return@withContext ConnectOutcome.Failed(FailureKind.POLICY_DENIED, "server has no AVP endpoint")
        val tls = transport == "avp-tls"
        val port = (if (tls) avp.tlsPort else avp.quicPort)
            ?: return@withContext ConnectOutcome.Failed(FailureKind.POLICY_DENIED, "no $transport port")
        val svc = AvpVpnService.obtain(context)
            ?: return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "VPN service did not start")
        val cfg = NativeConfig(
            host = req.server.host,
            port = port,
            binding = if (tls) "tls" else "quic",
            pins = avp.pins,
            seed = req.profile.avpKeySeed,
        )
        val h = NativeAvp.start(json.encodeToString(NativeConfig.serializer(), cfg), svc)
        if (h <= 0) return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "native start failed")
        handle = h
        val start = SystemClock.elapsedRealtime()
        var st: NativeStatus
        while (true) {
            st = json.decodeFromString(NativeStatus.serializer(), NativeAvp.status(h))
            if (st.state == "connected") break
            if (st.state == "failed" || st.state == "closed") {
                NativeAvp.stop(h)
                handle = 0
                return@withContext ConnectOutcome.Failed(
                    FailureKind.fromIdentifier(st.kind ?: "protocol"),
                    st.detail ?: "connection failed",
                    st.retry_after_ms,
                )
            }
            if (SystemClock.elapsedRealtime() - start > 25_000) {
                NativeAvp.stop(h)
                handle = 0
                return@withContext ConnectOutcome.Failed(FailureKind.TIMEOUT, "AVP connection timed out")
            }
            delay(100)
        }
        val pfd = svc.establish(st, req.settings.excludeLan)
        if (pfd == null) {
            NativeAvp.stop(h)
            handle = 0
            return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "VPN permission missing (establish failed)")
        }
        // Ownership of the descriptor moves to native code.
        if (!NativeAvp.attachTun(h, pfd.detachFd())) {
            NativeAvp.stop(h)
            handle = 0
            return@withContext ConnectOutcome.Failed(FailureKind.LOCAL_ERROR, "could not attach TUN")
        }
        log.i("AVP ($transport) up: ${st.ipv4 ?: ""} ${st.ipv6 ?: ""} mtu ${st.mtu}")
        ConnectOutcome.Up(tunnelAddress = st.ipv4 ?: st.ipv6, mtu = st.mtu, gateway = null, publicIp = st.egress.firstOrNull())
    }

    override suspend fun disconnect() {
        withContext(Dispatchers.IO) {
            val h = handle
            handle = 0
            if (h > 0) NativeAvp.stop(h)
            AvpVpnService.instance?.closeTun()
        }
    }

    override suspend fun status(): BackendStatus? = withContext(Dispatchers.IO) {
        val h = handle
        if (h <= 0) return@withContext null
        val st = json.decodeFromString(NativeStatus.serializer(), NativeAvp.status(h))
        val ended = st.state == "closed" || st.state == "failed"
        BackendStatus(
            rxBytes = st.rx,
            txBytes = st.tx,
            alive = !ended,
            endReason = if (ended) FailureKind.fromIdentifier(st.kind ?: "reset") else null,
            rttMs = st.rtt_ms,
            sentPackets = st.sent_packets,
            lostPackets = st.lost_packets,
        )
    }

    override fun onNetworkChanged(network: Network?) {
        val h = handle
        // QUIC connection migration: new protected socket, same session.
        if (h > 0 && network != null && transport == "avp-quic") NativeAvp.rebind(h)
    }
}
