package com.nyqorix.core

import com.nyqorix.core.account.AccountLinks
import com.nyqorix.core.netadapt.Action
import com.nyqorix.core.netadapt.CandidateKey
import com.nyqorix.core.netadapt.Event
import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.netadapt.StopReason
import com.nyqorix.core.netadapt.Supervisor
import com.nyqorix.core.profile.ProfileFiles
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class AccountTest {
    @Test
    fun botLinkFromBuildConfig() {
        val l = AccountLinks.of("Nyqorix_vpn", "")
        assertEquals("https://t.me/Nyqorix_vpn", l.botUrl)
        assertEquals("@Nyqorix_vpn", l.botHandle)
        // No portal configured: the cabinet button is hidden.
        assertNull(l.cabinetUrl)
        assertEquals("Nyqorix_vpn", AccountLinks.of(" @Nyqorix_vpn ", "").botUsername)
    }

    @Test
    fun invalidBotUsernameFallsBackToDefault() {
        for (bad in listOf("", "@", "1abc", "abc", "a b c d", "evil.com/x", "x\"y", "a".repeat(33), "https://t.me/x")) {
            assertNull(AccountLinks.normalizeBotUsername(bad), bad)
            assertEquals("https://t.me/${AccountLinks.DEFAULT_BOT}", AccountLinks.of(bad, "").botUrl, bad)
        }
        assertEquals("Abcd", AccountLinks.normalizeBotUsername("Abcd"))
        assertEquals("a" + "b".repeat(31), AccountLinks.normalizeBotUsername("a" + "b".repeat(31)))
    }

    @Test
    fun cabinetUrl() {
        assertEquals("https://vpn.example.com/cabinet", AccountLinks.cabinetUrl("https://vpn.example.com"))
        assertEquals("https://vpn.example.com/cabinet", AccountLinks.cabinetUrl(" https://VPN.example.com/ "))
        assertEquals("https://vpn.example.com/cabinet", AccountLinks.cabinetUrl("https://vpn.example.com/cabinet/"))
        assertEquals("https://example.com:8443/portal/cabinet", AccountLinks.cabinetUrl("https://example.com:8443/portal/"))
        assertEquals(
            "https://vpn.example.com/cabinet",
            AccountLinks.of("Nyqorix_vpn", "https://vpn.example.com").cabinetUrl,
        )
    }

    @Test
    fun cabinetUrlRejectsAnythingButPlainHttps() {
        for (bad in listOf(
            "",
            "   ",
            "http://vpn.example.com",
            "javascript:alert(1)",
            "intent://x#Intent;end",
            "vpn.example.com",
            "https://",
            "https://user:pw@vpn.example.com",
            "https://vpn.example.com/?a=b",
            "https://vpn.example.com/#x",
            "https://vpn example.com",
            "ftp://vpn.example.com",
        )) {
            assertNull(AccountLinks.cabinetUrl(bad), bad)
        }
    }

    @Test
    fun onlyInactiveSubscriptionAsksForRenewal() {
        assertTrue(AccountLinks.needsRenewal(FailureKind.SUBSCRIPTION_INACTIVE))
        FailureKind.entries.filter { it != FailureKind.SUBSCRIPTION_INACTIVE }.forEach { assertFalse(AccountLinks.needsRenewal(it), it.name) }
        assertFalse(AccountLinks.needsRenewal(null))
        // The renewal hint names the same bot as the default link.
        assertTrue(com.nyqorix.core.text.Messages.SUBSCRIPTION_HINT.contains("@${AccountLinks.DEFAULT_BOT}"))
    }

    @Test
    fun inactiveSubscriptionIsNotRetriedAutomatically() {
        val k = CandidateKey("s1", "wireguard")
        val s = Supervisor(listOf(k))
        assertEquals(Action.Connect(k), s.handle(Event.Start, 0, 0.0))
        assertEquals(
            Action.Stop(StopReason.Permanent(FailureKind.SUBSCRIPTION_INACTIVE)),
            s.handle(Event.ConnectFailed(k, FailureKind.SUBSCRIPTION_INACTIVE), 1, 0.0),
        )
        // Network changes and timer ticks do not bring it back (the app shows
        // «Продлить в Telegram»); only the user's «Повторить» (Event.Start) does.
        assertEquals(Action.Stay, s.handle(Event.NetworkChanged(false), 2, 0.0))
        assertEquals(Action.Stay, s.handle(Event.NetworkChanged(true), 3, 0.0))
        assertEquals(Action.Stay, s.handle(Event.Tick, 4, 0.0))
        assertEquals(Action.Connect(k), s.handle(Event.Start, 5, 0.0))
    }

    @Test
    fun profileFileKinds() {
        assertEquals(ProfileFiles.Kind.NYQORIX, ProfileFiles.kind("nyqorix-Телефон.nyqorix"))
        assertEquals(ProfileFiles.Kind.NYQORIX, ProfileFiles.kind("nyqorix-a_b_c.NYQORIX"))
        assertEquals(ProfileFiles.Kind.NYQORIX, ProfileFiles.kind("nyqorix-Устройство 1.nyqorix"))
        assertEquals(ProfileFiles.Kind.JSON, ProfileFiles.kind("profile.json"))
        assertEquals(ProfileFiles.Kind.WIREGUARD_CONFIG, ProfileFiles.kind("nyqorix-Telefon.conf"))
        assertEquals(ProfileFiles.Kind.OTHER, ProfileFiles.kind(null))
        assertEquals(ProfileFiles.Kind.OTHER, ProfileFiles.kind("msf:123"))
        assertEquals(ProfileFiles.Kind.OTHER, ProfileFiles.kind("nyqorix"))
        assertEquals(ProfileFiles.Kind.OTHER, ProfileFiles.kind("link.txt"))
    }

    @Test
    fun onlyWireGuardConfigsAreRefusedByName() {
        val reason = ProfileFiles.rejectReason("nyqorix-Telefon.conf")
        assertNotNull(reason)
        assertTrue(reason.contains(".nyqorix"))
        for (ok in listOf("nyqorix-x.nyqorix", "p.json", "link.txt", "msf:42", null)) {
            assertNull(ProfileFiles.rejectReason(ok), ok)
        }
        assertTrue("application/octet-stream" in ProfileFiles.PICKER_MIME_TYPES)
        assertTrue("application/json" in ProfileFiles.PICKER_MIME_TYPES)
    }
}
