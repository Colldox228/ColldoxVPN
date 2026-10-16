package com.nyqorix.core

import com.nyqorix.core.netadapt.Action
import com.nyqorix.core.netadapt.Backoff
import com.nyqorix.core.netadapt.BackoffPolicy
import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.netadapt.CandidateStats
import com.nyqorix.core.netadapt.Event
import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.netadapt.Preferences
import com.nyqorix.core.netadapt.Scope
import com.nyqorix.core.netadapt.StopReason
import com.nyqorix.core.netadapt.Supervisor
import com.nyqorix.core.netadapt.rank
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Ports of the Rust tests in common/netadapt — both must behave identically. */
class NetAdaptTest {
    private fun k(s: String, t: String) = CandidateKey(s, t)

    @Test
    fun identifiersMapToScopes() {
        assertEquals(Scope.PATH, FailureKind.fromIdentifier("timeout").scope)
        assertEquals(Scope.ACCOUNT, FailureKind.fromIdentifier("DEVICE_REVOKED").scope)
        assertEquals(Scope.SERVER_PERMANENT, FailureKind.fromIdentifier("pin_mismatch").scope)
        assertEquals(Scope.SERVER_TRANSIENT, FailureKind.fromIdentifier("SERVER_FULL").scope)
        assertEquals(FailureKind.PATH_MTU, FailureKind.fromIdentifier("MTU_TOO_SMALL"))
        for (id in listOf("SUBSCRIPTION_INACTIVE", "subscription_inactive")) {
            assertEquals(FailureKind.SUBSCRIPTION_INACTIVE, FailureKind.fromIdentifier(id))
        }
        assertEquals(Scope.ACCOUNT, FailureKind.SUBSCRIPTION_INACTIVE.scope)
        assertTrue(FailureKind.SUBSCRIPTION_INACTIVE.isPermanent)
        assertEquals(FailureKind.PROTOCOL_ERROR, FailureKind.fromIdentifier("something new"))
        assertEquals(FailureKind.PROVISIONING, com.nyqorix.core.netadapt.classifyAuthFailure(FailureKind.AUTH_FAILED, 1000, 1010))
        assertEquals(FailureKind.AUTH_FAILED, com.nyqorix.core.netadapt.classifyAuthFailure(FailureKind.AUTH_FAILED, 1000, 2000))
    }

    @Test
    fun backoffBoundsAndStop() {
        val p = BackoffPolicy()
        val b = Backoff(p)
        repeat(p.maxAttempts) { n ->
            val c = Backoff.ceilingMs(p, n)
            val d = b.nextDelayMs(0.999)!!
            assertTrue(d >= c / 2 && d <= c, "attempt $n: $d not in [${c / 2}, $c]")
        }
        assertNull(b.nextDelayMs(0.5), "gives up after maxAttempts")
        b.reset()
        assertTrue(b.nextDelayMs(0.5) != null)
        val t = Backoff(BackoffPolicy(maxElapsedMs = 10_000))
        assertEquals(9_000, t.nextDelayMs(0.0, 9_000))
        assertTrue(t.nextDelayMs(0.0, 2_000) != null)
        assertNull(t.nextDelayMs(0.0), "time budget exhausted")
    }

    @Test
    fun measuredQualityBeatsLastSuccess() {
        val a = k("s1", "wireguard")
        val b = k("s1", "nqx-quic")
        val sa = CandidateStats().apply {
            repeat(5) { addRtt(420.0) }
            addLoss(0.08)
            recordFailure(FailureKind.TIMEOUT, 0, 0)
            recordSuccess(400.0)
        }
        val sb = CandidateStats().apply { repeat(5) { recordSuccess(40.0) }; addLoss(0.0) }
        assertEquals(b, rank(mapOf(a to sa, b to sb), Preferences(), 1)[0].first)
    }

    @Test
    fun percentilesUseWindow() {
        val s = CandidateStats()
        for (v in 1..100) s.addRtt(v.toDouble())
        assertEquals(85.0, s.percentile(50.0))
        assertEquals(98.0, s.percentile(95.0))
    }

    private fun sup() = Supervisor(
        listOf(k("a", "wireguard"), k("a", "nqx-quic"), k("b", "wireguard")),
        BackoffPolicy(baseMs = 1000, capMs = 8000, maxAttempts = 3, maxElapsedMs = 60_000),
    )

    @Test
    fun failsOverThenBacksOffThenGivesUp() {
        val s = sup()
        var action = s.handle(Event.Start, 0, 0.5)
        var now = 0L
        var attempts = 0
        var waits = 0
        while (true) {
            action = when (val a = action) {
                is Action.Connect -> { attempts++; now += 10; s.handle(Event.ConnectFailed(a.key, FailureKind.TIMEOUT), now, 0.5) }
                is Action.Wait -> { waits++; now += a.ms; s.handle(Event.Tick, now, 0.5) }
                else -> break
            }
            assertTrue(attempts < 100, "runaway loop")
        }
        assertEquals(Action.Stop(StopReason.GaveUp(FailureKind.TIMEOUT)), action)
        assertEquals(3, waits)
        assertTrue(s.handle(Event.NetworkChanged(true), now + 1, 0.5) is Action.Connect)
    }

    @Test
    fun revokedStopsImmediately() {
        val s = sup()
        val c = s.handle(Event.Start, 0, 0.0) as Action.Connect
        assertEquals(Action.Stop(StopReason.Permanent(FailureKind.REVOKED)), s.handle(Event.ConnectFailed(c.key, FailureKind.REVOKED), 1, 0.0))
    }

    @Test
    fun subscriptionInactiveStopsImmediately() {
        val s = sup()
        val c = s.handle(Event.Start, 0, 0.0) as Action.Connect
        assertEquals(
            Action.Stop(StopReason.Permanent(FailureKind.SUBSCRIPTION_INACTIVE)),
            s.handle(Event.ConnectFailed(c.key, FailureKind.SUBSCRIPTION_INACTIVE), 1, 0.0),
        )
        // A live session closed with the code also stops (no reconnect loop).
        val s2 = sup()
        val k = (s2.handle(Event.Start, 0, 0.0) as Action.Connect).key
        s2.handle(Event.Connected(k, 30.0), 1, 0.0)
        assertEquals(
            Action.Stop(StopReason.Permanent(FailureKind.SUBSCRIPTION_INACTIVE)),
            s2.handle(Event.SessionEnded(k, FailureKind.SUBSCRIPTION_INACTIVE, 600.0), 2, 0.0),
        )
        // The user starts again after renewing: the supervisor connects.
        assertTrue(s2.handle(Event.Start, 3, 0.0) is Action.Connect)
    }

    @Test
    fun serverFullMovesToOtherServer() {
        val s = sup()
        val c = s.handle(Event.Start, 0, 0.0) as Action.Connect
        val next = s.handle(Event.ConnectFailed(c.key, FailureKind.SERVER_FULL, 30_000), 1, 0.0) as Action.Connect
        assertNotEquals(c.key.serverId, next.key.serverId)
    }

    @Test
    fun droppedSessionRetriesSameCandidateFirst() {
        val s = sup()
        val c = s.handle(Event.Start, 0, 0.0) as Action.Connect
        s.handle(Event.Connected(c.key, 30.0), 1, 0.0)
        assertEquals(Action.Connect(c.key), s.handle(Event.SessionEnded(c.key, FailureKind.IDLE_TIMEOUT, 600.0), 2, 0.0))
    }

    @Test
    fun offlineWaitsForNetwork() {
        val s = sup()
        val c = s.handle(Event.Start, 0, 0.0) as Action.Connect
        s.handle(Event.Connected(c.key, null), 1, 0.0)
        assertEquals(Action.WaitForNetwork, s.handle(Event.NetworkChanged(false), 2, 0.0))
        assertEquals(Action.Stay, s.handle(Event.Tick, 3, 0.0))
        assertTrue(s.handle(Event.NetworkChanged(true), 4, 0.0) is Action.Connect)
    }

    @Test
    fun manualTransportRestrictsCandidates() {
        val s = Supervisor(listOf(k("a", "wireguard"), k("a", "nqx-quic")), manualTransport = "nqx-quic")
        assertEquals(Action.Connect(k("a", "nqx-quic")), s.handle(Event.Start, 0, 0.0))
    }

    @Test
    fun sustainedLossSwitchesOnce() {
        val s = sup()
        s.handle(Event.Connected(k("b", "wireguard"), 40.0), 0, 0.0)
        s.handle(Event.Connected(k("b", "wireguard"), 40.0), 0, 0.0)
        s.handle(Event.Measurement(k("b", "wireguard"), 40.0, 0.0), 0, 0.0)
        s.handle(Event.Connected(k("a", "wireguard"), 40.0), 1, 0.0)
        val actions = (0 until 6).map { s.handle(Event.Measurement(k("a", "wireguard"), 80.0, 0.4), 2L + it, 0.0) }
        assertTrue(actions.take(4).all { it == Action.Stay }, "$actions")
        assertEquals(Action.Connect(k("b", "wireguard")), actions[4])
        assertEquals(1, actions.count { it is Action.Connect })
    }
}
