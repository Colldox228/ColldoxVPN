package org.aethervpn.core.netadapt

/** Mirror of `common/netadapt/src/backoff.rs`: equal-jitter backoff with a hard stop. */
data class BackoffPolicy(
    val baseMs: Long = 500,
    val capMs: Long = 30_000,
    val maxAttempts: Int = 12,
    val maxElapsedMs: Long = 5 * 60_000,
)

class Backoff(private val policy: BackoffPolicy) {
    var attempts: Int = 0
        private set
    private var elapsedMs: Long = 0

    /** Delay before the next attempt in ms, or null to give up. [rand01] ∈ [0, 1). */
    fun nextDelayMs(rand01: Double, retryAfterMs: Long? = null): Long? {
        if (attempts >= policy.maxAttempts || elapsedMs >= policy.maxElapsedMs) return null
        val c = ceilingMs(policy, attempts)
        val r = rand01.coerceIn(0.0, 1.0)
        var d = c / 2 + ((c - c / 2) * r).toLong()
        if (retryAfterMs != null) d = maxOf(d, minOf(retryAfterMs, 24L * 3600 * 1000))
        attempts++
        elapsedMs += d
        return d
    }

    fun reset() {
        attempts = 0
        elapsedMs = 0
    }

    companion object {
        fun ceilingMs(policy: BackoffPolicy, attempt: Int): Long {
            val shift = minOf(attempt, 30)
            val exp = if (policy.baseMs > (Long.MAX_VALUE shr shift)) Long.MAX_VALUE else policy.baseMs shl shift
            return minOf(exp, policy.capMs)
        }
    }
}
