package org.aethervpn.app.vpn

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.InputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.ByteBuffer

/**
 * Measurements inside the tunnel against the node's services (bound to the
 * tunnel gateway address, unreachable from the internet):
 * UDP echo on port 7 and the TCP speed test on port 7001.
 */
object Echo {
    data class Result(val rttMs: Double?, val lossRatio: Double)

    suspend fun measure(gateway: String, count: Int = 5, port: Int = 7): Result = withContext(Dispatchers.IO) {
        val rtts = mutableListOf<Double>()
        runCatching {
            DatagramSocket().use { sock ->
                sock.soTimeout = 800
                val addr = InetSocketAddress(InetAddress.getByName(gateway), port)
                repeat(count) { i ->
                    val payload = ByteBuffer.allocate(12).putInt(i).putLong(System.nanoTime()).array()
                    val t0 = System.nanoTime()
                    sock.send(DatagramPacket(payload, payload.size, addr))
                    val buf = ByteArray(64)
                    try {
                        while (true) {
                            val p = DatagramPacket(buf, buf.size)
                            sock.receive(p)
                            if (p.length >= 4 && ByteBuffer.wrap(buf, 0, 4).int == i) {
                                rtts += (System.nanoTime() - t0) / 1e6
                                break
                            }
                        }
                    } catch (_: SocketTimeoutException) {
                    }
                }
            }
        }
        val sorted = rtts.sorted()
        Result(sorted.getOrNull(sorted.size / 2), 1.0 - rtts.size.toDouble() / count)
    }
}

/** Throughput to the VPN server through the tunnel (not to the internet). */
object SpeedTest {
    data class Result(val downMbit: Double?, val upMbit: Double?, val error: String? = null)

    suspend fun run(gateway: String, bytes: Long = 20L * 1024 * 1024, port: Int = 7001): Result = withContext(Dispatchers.IO) {
        try {
            val down = transfer(gateway, port, 'D', bytes)
            val up = transfer(gateway, port, 'U', bytes)
            Result(down, up)
        } catch (e: Exception) {
            Result(null, null, e.message ?: e.javaClass.simpleName)
        }
    }

    private fun transfer(gateway: String, port: Int, mode: Char, bytes: Long): Double {
        Socket().use { s ->
            s.soTimeout = 30_000
            s.connect(InetSocketAddress(gateway, port), 5_000)
            val hdr = ByteBuffer.allocate(9).put(mode.code.toByte()).putLong(bytes).array()
            s.getOutputStream().write(hdr)
            val t0 = System.nanoTime()
            if (mode == 'D') {
                val n = drain(s.getInputStream())
                return n * 8 / ((System.nanoTime() - t0) / 1e9) / 1e6
            }
            val chunk = ByteArray(64 * 1024)
            var left = bytes
            val out = s.getOutputStream()
            while (left > 0) {
                val k = minOf(left, chunk.size.toLong()).toInt()
                out.write(chunk, 0, k)
                left -= k
            }
            out.flush()
            val resp = ByteArray(8)
            var got = 0
            while (got < 8) {
                val r = s.getInputStream().read(resp, got, 8 - got)
                if (r < 0) break
                got += r
            }
            // Server-measured receive time is the most accurate.
            val serverUs = ByteBuffer.wrap(resp).long
            val secs = if (got == 8 && serverUs > 0) serverUs / 1e6 else (System.nanoTime() - t0) / 1e9
            return bytes * 8 / secs / 1e6
        }
    }

    private fun drain(input: InputStream): Long {
        val buf = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            val r = input.read(buf)
            if (r < 0) return total
            total += r
        }
    }
}
