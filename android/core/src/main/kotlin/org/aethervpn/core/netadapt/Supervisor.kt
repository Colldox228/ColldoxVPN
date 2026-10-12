package org.aethervpn.core.netadapt

/** Mirror of `common/netadapt/src/supervisor.rs` (same rules, same tests). */
sealed interface Event {
    data object Start : Event
    data object Stop : Event
    data class Connected(val key: CandidateKey, val rttMs: Double?) : Event
    data class ConnectFailed(val key: CandidateKey, val kind: FailureKind, val retryAfterMs: Long? = null) : Event
    /** [kind] = null means a deliberate local close. */
    data class SessionEnded(val key: CandidateKey, val kind: FailureKind?, val connectedSecs: Double) : Event
    data class NetworkChanged(val available: Boolean) : Event
    data class Measurement(val key: CandidateKey, val rttMs: Double?, val loss: Double?) : Event
    data object Tick : Event
}

sealed interface Action {
    data class Connect(val key: CandidateKey) : Action
    data class Wait(val ms: Long) : Action
    data object Stay : Action
    data object WaitForNetwork : Action
    data class Stop(val reason: StopReason) : Action
}

sealed interface StopReason {
    data object UserRequested : StopReason
    data class GaveUp(val last: FailureKind?) : StopReason
    data class Permanent(val kind: FailureKind) : StopReason
    data class NoCandidates(val last: FailureKind?) : StopReason
}

sealed interface SupervisorState {
    data object Idle : SupervisorState
    data class Connecting(val key: CandidateKey) : SupervisorState
    data class Connected(val key: CandidateKey) : SupervisorState
    data object Waiting : SupervisorState
    data object Offline : SupervisorState
    data object Stopped : SupervisorState
}

private const val SWITCH_LOSS = 0.25
private const val SWITCH_MIN_MEASUREMENTS = 5

class Supervisor(
    candidates: List<CandidateKey>,
    private val policy: BackoffPolicy = BackoffPolicy(),
    private val prefs: Preferences = Preferences(),
    private val manualTransport: String? = null,
) {
    private val candidates = sortedMapOf<CandidateKey, CandidateStats>().apply { candidates.forEach { put(it, CandidateStats()) } }
    private val backoff = Backoff(policy)
    var state: SupervisorState = SupervisorState.Idle
        private set
    private val triedThisRound = sortedSetOf<CandidateKey>()
    private var lastFailure: FailureKind? = null
    private var gaveUp = false
    private var measurementsSinceConnect = 0

    fun stats(key: CandidateKey): CandidateStats? = candidates[key]

    private fun usable(): Map<CandidateKey, CandidateStats> =
        candidates.filterKeys { k -> manualTransport == null || k.transport == manualTransport }

    fun ranking(nowMs: Long) = rank(usable(), prefs, nowMs)

    private fun blockServer(server: String, kind: FailureKind, nowMs: Long, blockMs: Long) {
        for ((k, s) in candidates) if (k.serverId == server) {
            s.lastFailure = kind
            if (kind.isPermanent) s.blockedPermanently = true
            else s.blockedUntilMs = maxOf(s.blockedUntilMs ?: 0, nowMs + blockMs)
        }
    }

    private fun nextAttempt(nowMs: Long, rand01: Double, retryAfterMs: Long?): Action {
        val ranked = rank(usable(), prefs, nowMs)
        ranked.firstOrNull { it.first !in triedThisRound }?.let { (k, _) ->
            triedThisRound += k
            state = SupervisorState.Connecting(k)
            return Action.Connect(k)
        }
        if (usable().values.none { !it.blockedPermanently }) {
            state = SupervisorState.Stopped
            return Action.Stop(StopReason.NoCandidates(lastFailure))
        }
        triedThisRound.clear()
        val earliest = usable().values.filter { !it.blockedPermanently }.mapNotNull { it.blockedUntilMs }
            .map { maxOf(it - nowMs, 0) }.minOrNull()
        val floor = if (ranked.isNotEmpty()) retryAfterMs else listOfNotNull(earliest, retryAfterMs).maxOrNull()
        val d = backoff.nextDelayMs(rand01, floor)
        return if (d != null) {
            state = SupervisorState.Waiting
            Action.Wait(d)
        } else {
            state = SupervisorState.Stopped
            gaveUp = true
            Action.Stop(StopReason.GaveUp(lastFailure))
        }
    }

    private fun handleFailure(key: CandidateKey, kind: FailureKind, retryAfterMs: Long?, nowMs: Long, rand01: Double): Action {
        lastFailure = kind
        val consecutive = candidates[key]?.consecutiveFailures ?: 0
        val blockMs = maxOf(Backoff.ceilingMs(policy, consecutive), retryAfterMs ?: 0)
        when (kind.scope) {
            Scope.ACCOUNT, Scope.LOCAL -> {
                candidates[key]?.recordFailure(kind, nowMs, blockMs)
                state = SupervisorState.Stopped
                return Action.Stop(StopReason.Permanent(kind))
            }
            Scope.SERVER_PERMANENT, Scope.SERVER_TRANSIENT -> {
                candidates[key]?.recordFailure(kind, nowMs, blockMs)
                blockServer(key.serverId, kind, nowMs, blockMs)
            }
            Scope.PATH -> candidates[key]?.recordFailure(kind, nowMs, blockMs)
        }
        if (kind == FailureKind.PIN_MISMATCH && usable().values.none { !it.blockedPermanently }) {
            state = SupervisorState.Stopped
            return Action.Stop(StopReason.Permanent(kind))
        }
        return nextAttempt(nowMs, rand01, retryAfterMs)
    }

    fun handle(ev: Event, nowMs: Long, rand01: Double): Action = when (ev) {
        Event.Start -> {
            candidates.values.forEach { it.blockedPermanently = false; it.blockedUntilMs = null; it.consecutiveFailures = 0 }
            backoff.reset(); triedThisRound.clear(); gaveUp = false; lastFailure = null
            if (state == SupervisorState.Offline) Action.WaitForNetwork else nextAttempt(nowMs, rand01, null)
        }
        Event.Stop -> {
            state = SupervisorState.Stopped
            gaveUp = false
            Action.Stop(StopReason.UserRequested)
        }
        is Event.Connected -> {
            candidates[ev.key]?.recordSuccess(ev.rttMs)
            backoff.reset(); triedThisRound.clear()
            measurementsSinceConnect = 0
            state = SupervisorState.Connected(ev.key)
            Action.Stay
        }
        is Event.ConnectFailed ->
            if (state == SupervisorState.Stopped || state == SupervisorState.Idle) Action.Stay
            else handleFailure(ev.key, ev.kind, ev.retryAfterMs, nowMs, rand01)
        is Event.SessionEnded -> {
            candidates[ev.key]?.recordSessionEnd(ev.connectedSecs, ev.kind != null)
            val kind = ev.kind
            when {
                state == SupervisorState.Stopped -> Action.Stay
                kind == null -> { state = SupervisorState.Idle; Action.Stay }
                kind == FailureKind.SESSION_EXPIRED -> { state = SupervisorState.Connecting(ev.key); Action.Connect(ev.key) }
                kind.scope == Scope.PATH && state == SupervisorState.Connected(ev.key) -> {
                    candidates[ev.key]?.lastFailure = kind
                    lastFailure = kind
                    triedThisRound.clear(); triedThisRound += ev.key
                    state = SupervisorState.Connecting(ev.key)
                    Action.Connect(ev.key)
                }
                else -> handleFailure(ev.key, kind, null, nowMs, rand01)
            }
        }
        is Event.NetworkChanged ->
            if (!ev.available) {
                if (state == SupervisorState.Stopped && !gaveUp) Action.Stay
                else { state = SupervisorState.Offline; Action.WaitForNetwork }
            } else {
                candidates.values.forEach { it.clearPathBlocks() }
                backoff.reset(); triedThisRound.clear()
                when (state) {
                    is SupervisorState.Connected, is SupervisorState.Connecting -> Action.Stay
                    SupervisorState.Stopped -> if (!gaveUp) Action.Stay else { gaveUp = false; nextAttempt(nowMs, rand01, null) }
                    else -> { gaveUp = false; nextAttempt(nowMs, rand01, null) }
                }
            }
        is Event.Measurement -> {
            candidates[ev.key]?.let { s -> ev.rttMs?.let(s::addRtt); ev.loss?.let(s::addLoss) }
            if (state != SupervisorState.Connected(ev.key)) Action.Stay
            else {
                measurementsSinceConnect++
                val bad = (candidates[ev.key]?.loss ?: 0.0) >= SWITCH_LOSS
                val alt = if (bad && measurementsSinceConnect >= SWITCH_MIN_MEASUREMENTS)
                    rank(usable(), prefs, nowMs).firstOrNull { (k, _) ->
                        k != ev.key && candidates[k]?.let { s -> (s.availability ?: 0.0) >= 0.8 && (s.loss ?: 0.0) < SWITCH_LOSS / 2 } == true
                    }?.first else null
                if (alt != null) {
                    measurementsSinceConnect = 0
                    state = SupervisorState.Connecting(alt)
                    Action.Connect(alt)
                } else Action.Stay
            }
        }
        Event.Tick -> if (state == SupervisorState.Waiting) nextAttempt(nowMs, rand01, null) else Action.Stay
    }
}
