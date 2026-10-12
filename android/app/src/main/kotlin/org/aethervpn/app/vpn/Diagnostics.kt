package org.aethervpn.app.vpn

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import org.aethervpn.app.data.Settings
import org.aethervpn.app.log.AppLog
import org.aethervpn.core.netadapt.CandidateKey
import org.aethervpn.core.netadapt.Diagnosis
import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.netadapt.ProbeOutcome
import org.aethervpn.core.netadapt.ProbeReport
import org.aethervpn.core.netadapt.ProbeResult
import org.aethervpn.core.netadapt.diagnose
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.profile.TransportKind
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
                if (srv.avp?.quicPort != null) add(TransportKind.AVP_QUIC)
                if (srv.avp?.tlsPort != null) add(TransportKind.AVP_TLS)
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
                    else -> if (NativeAvp.available) nativeProbe(profile, srv, t) else {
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

    private suspend fun nativeProbe(profile: Profile, srv: org.aethervpn.core.profile.ServerEntry, t: TransportKind): ProbeOutcome =
        withContext(Dispatchers.IO) {
            val avp = srv.avp!!
            val cfg = NativeConfig(
                host = srv.host,
                port = (if (t == TransportKind.AVP_TLS) avp.tlsPort else avp.quicPort)!!,
                binding = if (t == TransportKind.AVP_TLS) "tls" else "quic",
                pins = avp.pins,
                seed = profile.avpKeySeed,
            )
            val noProtect = object : NativeAvp.Callbacks {
                // The VPN is down during diagnostics: sockets use the physical network.
                override fun protectSocket(fd: Int) = true
            }
            val res = runCatching {
                json.decodeFromString(NativeProbe.serializer(), NativeAvp.probe(Json.encodeToString(NativeConfig.serializer(), cfg), noProtect))
            }.getOrNull()
            when {
                res == null -> ProbeOutcome.Failed(FailureKind.LOCAL_ERROR)
                res.outcome == "ok" -> ProbeOutcome.Ok(res.rtt_ms ?: 0.0)
                else -> {
                    log.w("AVP probe ${srv.name}/${t.id}: ${res.kind} ${res.detail ?: ""}")
                    ProbeOutcome.Failed(FailureKind.fromIdentifier(res.kind ?: "protocol"))
                }
            }
        }
}
