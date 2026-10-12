package org.aethervpn.core.netadapt

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** Mirror of `common/netadapt/src/score.rs`. */
@Serializable
data class CandidateKey(
    @SerialName("server_id") val serverId: String,
    val transport: String,
) : Comparable<CandidateKey> {
    val isExperimental: Boolean get() = transport != "wireguard"
    val isUdp: Boolean get() = transport != "avp-tls"
    override fun compareTo(other: CandidateKey): Int =
        compareValuesBy(this, other, CandidateKey::serverId, CandidateKey::transport)
}

private const val RTT_WINDOW = 32
private const val EWMA_ALPHA = 0.3
private const val PRIOR_AVAILABILITY = 0.6

private fun ewma(prev: Double?, x: Double) = if (prev == null) x else prev + EWMA_ALPHA * (x - prev)

class CandidateStats {
    var attempts = 0
    var successes = 0
    var availability: Double? = null
    val rttMs = ArrayDeque<Double>()
    var loss: Double? = null
    var consecutiveFailures = 0
    var lastFailure: FailureKind? = null
    var drops = 0
    var connectedSecs = 0.0
    var blockedUntilMs: Long? = null
    var blockedPermanently = false

    fun recordSuccess(rtt: Double?) {
        attempts++; successes++
        consecutiveFailures = 0
        blockedUntilMs = null
        availability = ewma(availability, 1.0)
        rtt?.let(::addRtt)
    }

    fun recordFailure(kind: FailureKind, nowMs: Long, blockMs: Long) {
        attempts++
        consecutiveFailures++
        lastFailure = kind
        availability = ewma(availability, 0.0)
        if (kind.isPermanent) blockedPermanently = true else blockedUntilMs = nowMs + blockMs
    }

    fun addRtt(rtt: Double) {
        if (rtt.isFinite() && rtt >= 0) {
            if (rttMs.size == RTT_WINDOW) rttMs.removeFirst()
            rttMs.addLast(rtt)
        }
    }

    fun addLoss(ratio: Double) {
        loss = ewma(loss, ratio.coerceIn(0.0, 1.0))
    }

    fun recordSessionEnd(secs: Double, unexpected: Boolean) {
        connectedSecs += maxOf(secs, 0.0)
        if (unexpected) drops++
    }

    fun percentile(p: Double): Double? {
        if (rttMs.isEmpty()) return null
        val v = rttMs.sorted()
        val idx = Math.round((p / 100.0) * (v.size - 1)).toInt()
        return v[minOf(idx, v.size - 1)]
    }

    fun clearPathBlocks() {
        if (lastFailure?.let { it.scope == Scope.PATH } != false) {
            blockedUntilMs = null
            consecutiveFailures = 0
        }
    }

    fun eligible(nowMs: Long) = !blockedPermanently && (blockedUntilMs?.let { nowMs >= it } ?: true)
}

data class Preferences(val preferredServer: String? = null, val preferredTransport: String? = null)

/** Score in [0, 100]; higher is better. Identical weights to the Rust version. */
fun score(key: CandidateKey, s: CandidateStats, prefs: Preferences): Double {
    var total = 45.0 * (s.availability ?: PRIOR_AVAILABILITY)
    val p50 = s.percentile(50.0)
    val p95 = s.percentile(95.0)
    total += if (p50 != null) 20.0 * (1.0 - minOf(p50 / 500.0, 1.0)) else 10.0
    total += if (p50 != null && p95 != null) 10.0 * (1.0 - ((p95 - p50) / 300.0).coerceIn(0.0, 1.0)) else 5.0
    total += s.loss?.let { 10.0 * (1.0 - minOf(it * 10.0, 1.0)) } ?: 5.0
    total += if (s.connectedSecs > 0 || s.drops > 0) {
        val hours = maxOf(s.connectedSecs / 3600.0, 0.25)
        10.0 * (1.0 - minOf(s.drops / hours / 6.0, 1.0))
    } else 7.0
    total += if (key.isExperimental) 0.0 else 3.0
    if (prefs.preferredTransport == key.transport) total += 15.0
    if (prefs.preferredServer == key.serverId) total += 12.0
    return total.coerceIn(0.0, 100.0)
}

fun rank(candidates: Map<CandidateKey, CandidateStats>, prefs: Preferences, nowMs: Long): List<Pair<CandidateKey, Double>> =
    candidates.filter { it.value.eligible(nowMs) }
        .map { it.key to score(it.key, it.value, prefs) }
        .sortedWith(compareByDescending<Pair<CandidateKey, Double>> { it.second }.thenBy { it.first })
