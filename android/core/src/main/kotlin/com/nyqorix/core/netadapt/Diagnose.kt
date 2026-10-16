package com.nyqorix.core.netadapt

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** Mirror of `common/netadapt/src/diagnose.rs`. */
sealed interface ProbeOutcome {
    data class Ok(val rttMs: Double) : ProbeOutcome
    data class Failed(val kind: FailureKind) : ProbeOutcome
    data object NotAllowed : ProbeOutcome
}

data class ProbeResult(val key: CandidateKey, val outcome: ProbeOutcome)

data class ProbeReport(
    val networkAvailable: Boolean,
    val dnsFailedServers: List<String> = emptyList(),
    val probes: List<ProbeResult>,
)

@Serializable
enum class Verdict {
    @SerialName("ok") OK,
    @SerialName("no_network") NO_NETWORK,
    @SerialName("dns_failure") DNS_FAILURE,
    @SerialName("partially_blocked") PARTIALLY_BLOCKED,
    @SerialName("udp_blocked") UDP_BLOCKED,
    @SerialName("handshake_interrupted") HANDSHAKE_INTERRUPTED,
    @SerialName("server_unreachable") SERVER_UNREACHABLE,
    @SerialName("policy_restricted") POLICY_RESTRICTED,
    @SerialName("server_busy") SERVER_BUSY,
    @SerialName("server_identity_mismatch") SERVER_IDENTITY_MISMATCH,
    @SerialName("access_revoked") ACCESS_REVOKED,
    @SerialName("subscription_inactive") SUBSCRIPTION_INACTIVE,
    @SerialName("not_registered") NOT_REGISTERED,
    @SerialName("incompatible") INCOMPATIBLE,
}

data class Diagnosis(
    val verdict: Verdict,
    val working: List<CandidateKey>,
    val blocked: List<Pair<CandidateKey, FailureKind>>,
    val notAllowed: List<CandidateKey>,
    val recommendation: CandidateKey?,
)

const val EXPERIMENTAL_PENALTY_MS = 15.0
const val TCP_PENALTY_MS = 15.0

private fun effectiveRtt(k: CandidateKey, rtt: Double) =
    rtt + (if (k.isExperimental) EXPERIMENTAL_PENALTY_MS else 0.0) + (if (k.isUdp) 0.0 else TCP_PENALTY_MS)

fun diagnose(r: ProbeReport): Diagnosis {
    val working = mutableListOf<Pair<CandidateKey, Double>>()
    val blocked = mutableListOf<Pair<CandidateKey, FailureKind>>()
    val notAllowed = mutableListOf<CandidateKey>()
    for (p in r.probes) when (val o = p.outcome) {
        is ProbeOutcome.Ok -> working += p.key to o.rttMs
        is ProbeOutcome.Failed -> blocked += p.key to o.kind
        ProbeOutcome.NotAllowed -> notAllowed += p.key
    }
    // Rank by RTT plus penalties so the stable transport wins unless others are clearly better.
    working.sortWith(compareBy<Pair<CandidateKey, Double>> { effectiveRtt(it.first, it.second) }.thenBy { it.first.isExperimental }.thenBy { it.first })
    val recommendation = working.firstOrNull()?.first
    fun any(k: FailureKind) = blocked.any { it.second == k }
    fun allBlockedAre(pred: (FailureKind) -> Boolean) = blocked.isNotEmpty() && blocked.all { pred(it.second) }

    val verdict = when {
        !r.networkAvailable -> Verdict.NO_NETWORK
        any(FailureKind.PIN_MISMATCH) -> Verdict.SERVER_IDENTITY_MISMATCH
        any(FailureKind.REVOKED) -> Verdict.ACCESS_REVOKED
        any(FailureKind.SUBSCRIPTION_INACTIVE) -> Verdict.SUBSCRIPTION_INACTIVE
        working.isEmpty() && any(FailureKind.AUTH_FAILED) -> Verdict.NOT_REGISTERED
        working.isEmpty() && any(FailureKind.INCOMPATIBLE) -> Verdict.INCOMPATIBLE
        working.isNotEmpty() -> {
            val udpFailed = blocked.filter { it.first.isUdp }
            val tcpOk = working.any { !it.first.isUdp }
            val udpOk = working.any { it.first.isUdp }
            when {
                blocked.isEmpty() -> Verdict.OK
                tcpOk && !udpOk && udpFailed.isNotEmpty() && udpFailed.all { it.second == FailureKind.TIMEOUT || it.second == FailureKind.REFUSED } -> Verdict.UDP_BLOCKED
                else -> Verdict.PARTIALLY_BLOCKED
            }
        }
        r.probes.isNotEmpty() && r.probes.all { it.outcome == ProbeOutcome.NotAllowed } -> Verdict.POLICY_RESTRICTED
        r.dnsFailedServers.isNotEmpty() && allBlockedAre { it == FailureKind.DNS_FAILURE || it == FailureKind.TIMEOUT } -> Verdict.DNS_FAILURE
        allBlockedAre { it == FailureKind.RATE_LIMITED || it == FailureKind.SERVER_FULL || it == FailureKind.SERVER_SHUTDOWN } -> Verdict.SERVER_BUSY
        any(FailureKind.INTERRUPTED) -> Verdict.HANDSHAKE_INTERRUPTED
        notAllowed.isNotEmpty() -> Verdict.POLICY_RESTRICTED
        else -> Verdict.SERVER_UNREACHABLE
    }
    return Diagnosis(verdict, working.map { it.first }, blocked, notAllowed, recommendation)
}
