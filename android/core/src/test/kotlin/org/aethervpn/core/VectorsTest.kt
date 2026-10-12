package org.aethervpn.core

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.double
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.aethervpn.core.netadapt.CandidateKey
import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.netadapt.ProbeOutcome
import org.aethervpn.core.netadapt.ProbeReport
import org.aethervpn.core.netadapt.ProbeResult
import org.aethervpn.core.netadapt.Verdict
import org.aethervpn.core.netadapt.diagnose
import org.aethervpn.core.profile.Profile
import org.aethervpn.core.profile.ProfileException
import org.aethervpn.core.profile.TransportKind
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** Cross-language vectors produced by / checked against the Rust implementation. */
class VectorsTest {
    private val dir = File(System.getProperty("aether.vectors") ?: "../../tests/vectors")

    @Test
    fun rustGeneratedProfileParses() {
        val link = File(dir, "profile/valid.link").readText()
        val p = Profile.parse(link)
        assertEquals("Телефон Ани", p.deviceName)
        assertEquals(2, p.servers.size)
        assertEquals("10.66.0.5/32", p.servers[0].wg!!.ipv4)
        assertEquals(listOf(4500), p.servers[0].wg!!.altPorts)
        assertEquals(listOf(TransportKind.WIREGUARD, TransportKind.AVP_QUIC), p.policy.allowedTransports)
        assertEquals(p, Profile.parse(File(dir, "profile/valid.json").readText()), "JSON and link decode identically")
        // Round trip through our own encoder.
        assertEquals(p, Profile.parse(p.toLink()))
        // Policy: TLS is in the profile but not allowed.
        assertEquals(listOf(TransportKind.WIREGUARD, TransportKind.AVP_QUIC), p.transportsFor(p.servers[0], experimentalEnabled = true))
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
        assertFailsWith<ProfileException> { Profile.parse("aether://import/!!!") }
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

    private fun key(o: JsonObject) = CandidateKey(o["server_id"]!!.jsonPrimitive.content, o["transport"]!!.jsonPrimitive.content)
}
