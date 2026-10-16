package com.nyqorix.core.profile

import java.util.Locale

/**
 * Profile files accepted by the import screen and by "open with" from other
 * apps. The bot sends `nyqorix-<имя>.nyqorix` (profile JSON) as
 * `application/json`; file managers report the unknown extension as
 * `application/octet-stream`. Whatever the name, the content is still
 * validated by [Profile.parse] and the import is always confirmed by the user.
 */
object ProfileFiles {
    const val EXTENSION = "nyqorix"

    /** MIME types offered in the file picker (plain text: a saved profile link). */
    val PICKER_MIME_TYPES = listOf("application/octet-stream", "application/json", "text/plain")

    enum class Kind { NYQORIX, JSON, WIREGUARD_CONFIG, OTHER }

    /** Classifies a file by the name the providing app reports (may be null). */
    fun kind(displayName: String?): Kind {
        val name = displayName?.trim().orEmpty()
        if (!name.contains('.')) return Kind.OTHER
        return when (name.substringAfterLast('.').lowercase(Locale.ROOT)) {
            EXTENSION -> Kind.NYQORIX
            "json" -> Kind.JSON
            "conf" -> Kind.WIREGUARD_CONFIG
            else -> Kind.OTHER
        }
    }

    /**
     * Why a file is refused before it is read, or null to go on. Only a
     * WireGuard configuration is refused up front: the bot issues those for
     * the official WireGuard apps, and the explanation is clearer than a parse error.
     */
    fun rejectReason(displayName: String?): String? = when (kind(displayName)) {
        Kind.WIREGUARD_CONFIG ->
            "это конфигурация WireGuard (.conf) — откройте её в приложении WireGuard или получите в боте профиль для этого приложения (файл .$EXTENSION)"
        else -> null
    }
}
