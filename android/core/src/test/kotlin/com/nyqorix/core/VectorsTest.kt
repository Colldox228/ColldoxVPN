package com.nyqorix.core

import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.netadapt.ProbeOutcome
import com.nyqorix.core.netadapt.ProbeReport
import com.nyqorix.core.netadapt.ProbeResult
import com.nyqorix.core.netadapt.Scope
import com.nyqorix.core.netadapt.Verdict
import com.nyqorix.core.netadapt.diagnose
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.ProfileException
import com.nyqorix.core.profile.TransportKind
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.double
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** Cross-language vectors produced by / checked against the Rust implementation. */
class VectorsTest {
    private val dir = File(System.getProperty("nyqorix.vectors") ?: "../../tests/vectors")

    @Test
    fun rustGeneratedProfileParses() {
        val link = File(dir, "profile/valid.link").readText()
        val p = Profile.parse(link)
        assertEquals("Телефон Ани", p.deviceName)
        assertEquals(2, p.servers.size)
        assertEquals("10.66.0.5/32", p.servers[0].wg!!.ipv4)
        assertEquals(listOf(4500), p.servers[0].wg!!.altPorts)
        assertEquals(listOf(TransportKind.WIREGUARD, TransportKind.NQX_QUIC), p.policy.allowedTransports)
        assertEquals(p, Profile.parse(File(dir, "profile/valid.json").readText()), "JSON and link decode identically")
        // Round trip through our own encoder.
        assertEquals(p, Profile.parse(p.toLink()))
        // Policy: TLS is in the profile but not allowed.
        assertEquals(listOf(TransportKind.WIREGUARD, TransportKind.NQX_QUIC), p.transportsFor(p.servers[0], experimentalEnabled = true))
        assertEquals(listOf(TransportKind.WIREGUARD), p.transportsFor(p.servers[0], experimentalEnabled = false))
        assertFalse(p.toString().contains(p.wgPrivateKey), "toString must not leak keys")
        assertEquals("10.66.0.1", p.servers[0].wg!!.gateway)
        // Forward compatibility: a profile with unknown fields parses to the same value.
        assertEquals(p, Profile.parse(File(dir, "profile/valid-with-unknown-fields.json").readText()))
    }

    @Test
    fun invalidProfilesAreRejectedLikeRust() {
        val cases = Json.parseToJsonElement(File(dir, "profile/invalid.json").readText()).jsonObject["cases"]!!.jsonArray
        assertTrue(cases.size >= 10)
        for (c in cases) {
            val name = c.jsonObject["name"]!!.jsonPrimitive.content
            val text = c.jsonObject["profile"].toString()
            assertFailsWith<ProfileException>("must reject: $name") { Profile.parse(text) }
        }
        assertFailsWith<ProfileException> { Profile.parse("https://example.com") }
        assertFailsWith<ProfileException> { Profile.parse("nyqorix://import/!!!") }
    }

    @Test
    fun diagnoseVectorsMatchRust() {
        val cases = Json.parseToJsonElement(File(dir, "netadapt/diagnose.json").readText()).jsonObject["cases"]!!.jsonArray
        assertTrue(cases.size >= 10)
        for (c in cases) {
            val o = c.jsonObject
            val r = o["report"]!!.jsonObject
            val report = ProbeReport(
                networkAvailable = r["network_available"]!!.jsonPrimitive.content.toBoolean(),
                dnsFailedServers = r["dns_failed_servers"]?.jsonArray?.map { it.jsonPrimitive.content } ?: emptyList(),
                probes = r["probes"]!!.jsonArray.map { pe ->
                    val p = pe.jsonObject
                    val key = key(p["key"]!!.jsonObject)
                    val outcome = when (p["outcome"]!!.jsonPrimitive.content) {
                        "ok" -> ProbeOutcome.Ok(p["rtt_ms"]!!.jsonPrimitive.double)
                        "failed" -> ProbeOutcome.Failed(Json.decodeFromString(FailureKind.serializer(), "\"" + p["kind"]!!.jsonPrimitive.content + "\""))
                        else -> ProbeOutcome.NotAllowed
                    }
                    ProbeResult(key, outcome)
                },
            )
            val d = diagnose(report)
            val name = o["name"]!!.jsonPrimitive.content
            val expected = Json.decodeFromString(Verdict.serializer(), "\"" + o["verdict"]!!.jsonPrimitive.content + "\"")
            assertEquals(expected, d.verdict, "case '$name'")
            val rec = o["recommendation"]
            assertEquals(if (rec == null || rec is JsonNull) null else key(rec.jsonObject), d.recommendation, "case '$name'")
        }
    }

    @Test
    fun failureIdentifierVectorsMatchRust() {
        val cases = Json.parseToJsonElement(File(dir, "netadapt/failures.json").readText()).jsonObject["cases"]!!.jsonArray
        assertTrue(cases.size >= 30)
        for (c in cases) {
            val o = c.jsonObject
            val id = o["identifier"]!!.jsonPrimitive.content
            val k = FailureKind.fromIdentifier(id)
            val expected = Json.decodeFromString(FailureKind.serializer(), "\"" + o["kind"]!!.jsonPrimitive.content + "\"")
            assertEquals(expected, k, "identifier '$id'")
            assertEquals(Scope.valueOf(o["scope"]!!.jsonPrimitive.content.uppercase()), k.scope, "identifier '$id'")
            assertEquals(o["permanent"]!!.jsonPrimitive.boolean, k.isPermanent, "identifier '$id'")
        }
        assertTrue(cases.any { it.jsonObject["identifier"]!!.jsonPrimitive.content == "SUBSCRIPTION_INACTIVE" })
    }

    private fun key(o: JsonObject) = CandidateKey(o["server_id"]!!.jsonPrimitive.content, o["transport"]!!.jsonPrimitive.content)
}
