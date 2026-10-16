package com.nyqorix.core.account

import com.nyqorix.core.netadapt.FailureKind
import java.net.URI
import java.net.URISyntaxException
import java.util.Locale

/**
 * Where the account (subscription, balance, devices) is managed: the Telegram
 * bot and, when the build knows it, the web cabinet (docs/PORTAL_DESIGN.md
 * §8–§9). Built from BuildConfig values; an invalid value never turns into a
 * link that points somewhere unexpected.
 */
class AccountLinks private constructor(
    /** Bot username without "@". */
    val botUsername: String,
    /** `<portal>/cabinet`, or null when the build has no portal (the button is hidden). */
    val cabinetUrl: String?,
) {
    /** Opens the bot in the Telegram app (or in the browser). */
    val botUrl: String get() = "https://t.me/$botUsername"

    /** "@Nyqorix_vpn", for texts. */
    val botHandle: String get() = "@$botUsername"

    companion object {
        const val DEFAULT_BOT = "Nyqorix_vpn"

        /** Telegram usernames: a letter, then letters, digits and "_"; 4–32 characters. */
        private val USERNAME = Regex("^[A-Za-z][A-Za-z0-9_]{3,31}$")

        fun of(botUsername: String, portalUrl: String): AccountLinks =
            AccountLinks(normalizeBotUsername(botUsername) ?: DEFAULT_BOT, cabinetUrl(portalUrl))

        /** "Nyqorix_vpn" or "@Nyqorix_vpn" → "Nyqorix_vpn"; anything else → null. */
        fun normalizeBotUsername(raw: String): String? = raw.trim().removePrefix("@").takeIf { USERNAME.matches(it) }

        /**
         * The cabinet entry point `<portal>/cabinet` (the portal sends visitors
         * without a session to its login page). Only absolute https URLs without
         * credentials, query or fragment are accepted; blank or invalid → null.
         */
        fun cabinetUrl(portalUrl: String): String? {
            val raw = portalUrl.trim()
            if (raw.isEmpty()) return null
            val u = try {
                URI(raw)
            } catch (e: URISyntaxException) {
                return null
            }
            if (!u.scheme.equals("https", ignoreCase = true)) return null
            val host = u.host?.lowercase(Locale.ROOT)
            if (host.isNullOrEmpty() || u.rawUserInfo != null || u.rawQuery != null || u.rawFragment != null) return null
            val port = if (u.port != -1) ":${u.port}" else ""
            val path = u.rawPath.orEmpty().trimEnd('/').removeSuffix("/cabinet")
            return "https://$host$port$path/cabinet"
        }

        /** The failure that only renewing the subscription fixes (retrying alone will not help). */
        fun needsRenewal(kind: FailureKind?): Boolean = kind == FailureKind.SUBSCRIPTION_INACTIVE
    }
}
