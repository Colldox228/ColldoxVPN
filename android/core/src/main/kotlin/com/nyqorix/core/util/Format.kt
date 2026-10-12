package com.nyqorix.core.util

import java.util.Locale

/** Human-readable formatting (Russian units). */
object Format {
    fun bytes(n: Long): String {
        if (n < 1024) return "$n Б"
        val units = listOf("КБ", "МБ", "ГБ", "ТБ")
        var v = n.toDouble()
        var i = -1
        while (v >= 1024 && i < units.lastIndex) { v /= 1024; i++ }
        return String.format(Locale.ROOT, if (v < 10) "%.2f %s" else if (v < 100) "%.1f %s" else "%.0f %s", v, units[i])
    }

    /** Bits per second. */
    fun bitrate(bitsPerSec: Double): String = when {
        bitsPerSec < 1_000 -> String.format(Locale.ROOT, "%.0f бит/с", bitsPerSec)
        bitsPerSec < 1_000_000 -> String.format(Locale.ROOT, "%.1f Кбит/с", bitsPerSec / 1e3)
        bitsPerSec < 1_000_000_000 -> String.format(Locale.ROOT, "%.1f Мбит/с", bitsPerSec / 1e6)
        else -> String.format(Locale.ROOT, "%.2f Гбит/с", bitsPerSec / 1e9)
    }

    fun duration(seconds: Long): String {
        val h = seconds / 3600
        val m = (seconds % 3600) / 60
        val s = seconds % 60
        return if (h > 0) String.format(Locale.ROOT, "%d:%02d:%02d", h, m, s) else String.format(Locale.ROOT, "%02d:%02d", m, s)
    }
}

/** Removes secrets from log lines before they are stored or shared. */
object Redactor {
    private val link = Regex("""nyqorix://import/[A-Za-z0-9_\-=]+""")
    private val key32 = Regex("""(?<![A-Za-z0-9+/])[A-Za-z0-9+/]{43}=(?![A-Za-z0-9+/=])""")
    private val token = Regex("""(?i)(bearer\s+)[A-Za-z0-9._\-]{16,}""")

    fun redact(line: String): String = line
        .replace(link, "nyqorix://import/<redacted>")
        .replace(token) { it.groupValues[1] + "<redacted>" }
        .replace(key32, "<key-redacted>")
}
