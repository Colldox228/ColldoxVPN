package com.nyqorix.app.vpn

import com.nyqorix.app.data.Settings
import com.nyqorix.app.log.AppLog
import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.netadapt.Diagnosis
import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.netadapt.ProbeOutcome
import com.nyqorix.core.netadapt.ProbeReport
import com.nyqorix.core.netadapt.ProbeResult
import com.nyqorix.core.netadapt.diagnose
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.TransportKind
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import java.net.InetAddress

/**
 * Network diagnostics: probes every server × transport from the current
 * network and explains the result. Runs while the VPN is disconnected so
 * that probes use the physical network.
 */
class Diagnostics(private val log: AppLog, private val network: NetworkMonitor, private val tunnel: TunnelManager) {
    data class Entry(val serverName: String, val key: CandidateKey, val outcome: ProbeOutcome, val note: String? = null)
    data class Report(val entries: List<Entry>, val diagnosis: Diagnosis, val skipped: List<String>)

    @Serializable
    private data class NativeProbe(val outcome: String, val rtt_ms: Double? = null, val kind: String? = null, val detail: String? = null)

    private val json = Json { ignoreUnknownKeys = true }

    suspend fun run(profile: Profile, settings: Settings, progress: (String) -> Unit): Report {
        val entries = mutableListOf<Entry>()
        val dnsFailed = mutableListOf<String>()
        val skipped = mutableListOf<String>()
        val networkOk = network.hasValidatedNetwork()
        for (srv in profile.servers) {
            if (!Profile.isIpLiteral(srv.host)) {
                progress("${srv.name}: DNS")
                val ok = withContext(Dispatchers.IO) {
                    withTimeoutOrNull(5_000) { runCatching { InetAddress.getAllByName(srv.host) }.isSuccess } == true
                }
                if (!ok) dnsFailed += srv.id
            }
            val allowed = profile.transportsFor(srv, settings.experimental)
            val present = buildList {
                if (srv.wg != null) add(TransportKind.WIREGUARD)
                if (srv.nqx?.quicPort != null) add(TransportKind.NQX_QUIC)
                if (srv.nqx?.tlsPort != null) add(TransportKind.NQX_TLS)
            }
            for (t in present) {
                val key = CandidateKey(srv.id, t.id)
                if (t !in allowed) {
                    entries += Entry(srv.name, key, ProbeOutcome.NotAllowed)
                    continue
                }
                if (srv.id in dnsFailed) {
                    entries += Entry(srv.name, key, ProbeOutcome.Failed(FailureKind.DNS_FAILURE))
                    continue
                }
                progress("${srv.name}: ${t.id}")
                val outcome: ProbeOutcome? = when (t) {
                    TransportKind.WIREGUARD -> tunnel.wireguard.probe(profile, srv).fold(
                        onSuccess = { ProbeOutcome.Ok(it) },
                        onFailure = { e ->
                            log.w("WireGuard probe ${srv.name}: ${e.message}")
                            ProbeOutcome.Failed(if (e is WireGuardBackend.ProbeTimeout) FailureKind.TIMEOUT else FailureKind.LOCAL_ERROR)
                        },
                    )
                    else -> if (NativeNqx.available) nativeProbe(profile, srv, t) else {
                        skipped += "${srv.name}/${t.id}"
                        null
                    }
                }
                outcome?.let { entries += Entry(srv.name, key, it) }
            }
        }
        val report = ProbeReport(networkOk, dnsFailed, entries.map { ProbeResult(it.key, it.outcome) })
        val d = diagnose(report)
        log.i("diagnostics: ${d.verdict}, working=${d.working.map { "${it.serverId}/${it.transport}" }}")
        return Report(entries, d, skipped)
    }

    private suspend fun nativeProbe(profile: Profile, srv: com.nyqorix.core.profile.ServerEntry, t: TransportKind): ProbeOutcome =
        withContext(Dispatchers.IO) {
            val nqx = srv.nqx!!
            val cfg = NativeConfig(
                host = srv.host,
                port = (if (t == TransportKind.NQX_TLS) nqx.tlsPort else nqx.quicPort)!!,
                binding = if (t == TransportKind.NQX_TLS) "tls" else "quic",
                pins = nqx.pins,
                seed = profile.nqxKeySeed,
            )
            val noProtect = object : NativeNqx.Callbacks {
                // The VPN is down during diagnostics: sockets use the physical network.
                override fun protectSocket(fd: Int) = true
            }
            val res = runCatching {
                json.decodeFromString(NativeProbe.serializer(), NativeNqx.probe(Json.encodeToString(NativeConfig.serializer(), cfg), noProtect))
            }.getOrNull()
            when {
                res == null -> ProbeOutcome.Failed(FailureKind.LOCAL_ERROR)
                res.outcome == "ok" -> ProbeOutcome.Ok(res.rtt_ms ?: 0.0)
                else -> {
                    log.w("NQX probe ${srv.name}/${t.id}: ${res.kind} ${res.detail ?: ""}")
                    ProbeOutcome.Failed(FailureKind.fromIdentifier(res.kind ?: "protocol"))
                }
            }
        }
}
