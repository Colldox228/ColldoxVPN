package org.aethervpn.app.log

import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.aethervpn.core.util.Redactor
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * In-memory diagnostic log shown in the app and shareable by the user.
 * Every line passes through [Redactor] first, so keys, profile links and
 * tokens never reach the log, logcat or a shared report.
 */
class AppLog(private val capacity: Int = 600) {
    private val _lines = MutableStateFlow<List<String>>(emptyList())
    val lines: StateFlow<List<String>> = _lines.asStateFlow()
    private val fmt = SimpleDateFormat("HH:mm:ss", Locale.ROOT)

    fun i(msg: String) = add("I", msg)
    fun w(msg: String) = add("W", msg)
    fun e(msg: String, t: Throwable? = null) = add("E", if (t != null) "$msg: ${t.javaClass.simpleName}: ${t.message}" else msg)

    @Synchronized
    private fun add(level: String, msg: String) {
        val clean = Redactor.redact(msg)
        val line = "${fmt.format(Date())} $level $clean"
        when (level) {
            "E" -> Log.e(TAG, clean)
            "W" -> Log.w(TAG, clean)
            else -> Log.i(TAG, clean)
        }
        val next = _lines.value + line
        _lines.value = if (next.size > capacity) next.takeLast(capacity) else next
    }

    fun clear() {
        _lines.value = emptyList()
    }

    companion object {
        private const val TAG = "Aether"
    }
}
