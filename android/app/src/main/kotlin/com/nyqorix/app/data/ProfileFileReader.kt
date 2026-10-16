package com.nyqorix.app.data

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import com.nyqorix.core.profile.Profile

/**
 * Reads a profile file (.nyqorix / .json) chosen in the picker or opened from
 * another app. The contents (private keys) are returned to the caller only;
 * nothing is logged or cached here.
 */
object ProfileFileReader {
    /** The file name as the providing app reports it, if any. */
    fun displayName(resolver: ContentResolver, uri: Uri): String? {
        val fromProvider = runCatching {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                val i = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                if (i >= 0 && c.moveToFirst()) c.getString(i) else null
            }
        }.getOrNull()
        return fromProvider ?: uri.lastPathSegment
    }

    /** At most [Profile.MAX_INPUT] bytes as UTF-8; null when unreadable or larger (profiles are small). */
    fun read(resolver: ContentResolver, uri: Uri): String? = runCatching {
        resolver.openInputStream(uri)?.use { s ->
            val buf = s.readAtMost(Profile.MAX_INPUT + 1)
            if (buf.size > Profile.MAX_INPUT) null else String(buf, Charsets.UTF_8)
        }
    }.getOrNull()

    /** InputStream.readNBytes is API 33+; minSdk is 26. */
    private fun java.io.InputStream.readAtMost(max: Int): ByteArray {
        val out = java.io.ByteArrayOutputStream()
        val buf = ByteArray(4096)
        while (out.size() < max) {
            val n = read(buf, 0, minOf(buf.size, max - out.size()))
            if (n < 0) break
            out.write(buf, 0, n)
        }
        return out.toByteArray()
    }
}
