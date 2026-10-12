package org.aethervpn.core

import org.aethervpn.core.netadapt.FailureKind
import org.aethervpn.core.netadapt.Verdict
import org.aethervpn.core.text.Messages
import org.aethervpn.core.util.Format
import org.aethervpn.core.util.Redactor
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class UtilTest {
    @Test
    fun formatting() {
        assertEquals("512 Б", Format.bytes(512))
        assertEquals("1.50 КБ", Format.bytes(1536))
        assertEquals("12.0 МБ", Format.bytes(12L * 1024 * 1024))
        assertEquals("48.3 Мбит/с", Format.bitrate(48_300_000.0))
        assertEquals("01:05", Format.duration(65))
        assertEquals("2:00:05", Format.duration(7205))
    }

    @Test
    fun redactsSecrets() {
        val key = "ERERERERERERERERERERERERERERERERERERERERERE="
        val line = "import aether://import/eyJ2IjoxfQ key=$key Authorization: Bearer abcdefabcdefabcdef1234"
        val r = Redactor.redact(line)
        assertFalse(r.contains("eyJ2IjoxfQ"))
        assertFalse(r.contains(key))
        assertFalse(r.contains("abcdefabcdefabcdef1234"))
        assertTrue(r.contains("<redacted>"))
        // Ordinary text and IPs stay readable.
        assertEquals("connected to 203.0.113.10:51820", Redactor.redact("connected to 203.0.113.10:51820"))
    }

    @Test
    fun profileErrorsDoNotQuoteSecrets() {
        val secret = "c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0c2U"
        for (bad in listOf("{\"v\":1,\"wg_private_key\":\"$secret\" oops}", "{\"v\":1,\"wg_private_key\":\"$secret\",\"servers\":7}")) {
            val e = runCatching { org.aethervpn.core.profile.Profile.parse(bad) }.exceptionOrNull()
            assertTrue(e is org.aethervpn.core.profile.ProfileException, "rejected: $e")
            assertFalse(e.message!!.contains(secret), "message leaks input: ${e.message}")
        }
    }

    @Test
    fun everyVerdictAndFailureHasText() {
        Verdict.entries.forEach { assertTrue(Messages.verdict(it).isNotBlank()) }
        FailureKind.entries.forEach { val (t, h) = Messages.failure(it); assertTrue(t.isNotBlank() && h.isNotBlank()) }
    }
}
