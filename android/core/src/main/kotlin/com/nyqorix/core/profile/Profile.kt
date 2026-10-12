package com.nyqorix.core.profile

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import java.util.Base64

/**
 * Device profile — mirror of `common/nyqorix-common/src/profile.rs`
 * (docs/PROFILE_FORMAT.md). Validation rules are identical and are checked
 * against the shared vectors in tests/vectors/profile.
 */
@Serializable
enum class TransportKind(val id: String, val experimental: Boolean) {
    @SerialName("wireguard") WIREGUARD("wireguard", false),
    @SerialName("nqx-quic") NQX_QUIC("nqx-quic", true),
    @SerialName("nqx-tls") NQX_TLS("nqx-tls", true);

    companion object {
        fun fromId(id: String): TransportKind? = entries.firstOrNull { it.id == id }
    }
}

@Serializable
data class WgEndpoint(
    val port: Int,
    @SerialName("public_key") val publicKey: String,
    @SerialName("alt_ports") val altPorts: List<Int> = emptyList(),
    val ipv4: String? = null,
    val ipv6: String? = null,
    val mtu: Int,
    /** Server address inside the tunnel (latency probes, speed test). */
    val gateway: String? = null,
)

@Serializable
data class NqxEndpoint(
    @SerialName("quic_port") val quicPort: Int? = null,
    @SerialName("tls_port") val tlsPort: Int? = null,
    val pins: List<String>,
)

@Serializable
data class ServerEntry(
    val id: String,
    val name: String,
    val country: String? = null,
    val host: String,
    @SerialName("egress_ips") val egressIps: List<String> = emptyList(),
    val wg: WgEndpoint? = null,
    val nqx: NqxEndpoint? = null,
)

@Serializable
data class Policy(
    @SerialName("allowed_transports") val allowedTransports: List<TransportKind> = emptyList(),
    @SerialName("allow_experimental") val allowExperimental: Boolean = false,
)

class ProfileException(message: String) : Exception(message)

@Serializable
data class Profile(
    val v: Int,
    val provider: String,
    @SerialName("device_id") val deviceId: String,
    @SerialName("device_name") val deviceName: String,
    @SerialName("issued_at") val issuedAt: Long,
    @SerialName("wg_private_key") val wgPrivateKey: String,
    @SerialName("wg_preshared_key") val wgPresharedKey: String,
    @SerialName("nqx_key_seed") val nqxKeySeed: String,
    /** Diagnostics-only WireGuard key (server peer without allowed IPs). */
    @SerialName("wg_probe_key") val wgProbeKey: String? = null,
    val dns: List<String>,
    val servers: List<ServerEntry>,
    val policy: Policy = Policy(),
) {
    /** Never print key material (logs, crash reports). */
    override fun toString(): String =
        "Profile(provider=$provider, device=$deviceName, servers=${servers.map { it.id }}, keys=<redacted>)"

    fun server(idOrName: String): ServerEntry? =
        servers.firstOrNull { it.id == idOrName || it.name.equals(idOrName, ignoreCase = true) }

    /** Transports usable for [server] under the administrator policy. */
    fun transportsFor(server: ServerEntry, experimentalEnabled: Boolean): List<TransportKind> {
        val out = buildList {
            if (server.wg != null) add(TransportKind.WIREGUARD)
            server.nqx?.let {
                if (it.quicPort != null) add(TransportKind.NQX_QUIC)
                if (it.tlsPort != null) add(TransportKind.NQX_TLS)
            }
        }
        return out
            .filter { policy.allowedTransports.isEmpty() || it in policy.allowedTransports }
            .filter { !it.experimental || (policy.allowExperimental && experimentalEnabled) }
    }

    fun validate() {
        if (v != VERSION) throw ProfileException("profile version $v is not supported (supported: $VERSION); update the app")
        require(validText(provider, 64)) { "provider name" }
        require(validText(deviceId, 64) && validText(deviceName, 64)) { "device id/name" }
        require(dns.size <= MAX_DNS && dns.all(::isIpLiteral)) { "dns" }
        require(servers.isNotEmpty() && servers.size <= MAX_SERVERS) { "profile must list 1..32 servers" }
        listOfNotNull(wgPrivateKey, wgPresharedKey, nqxKeySeed, wgProbeKey).forEach { require(isKey32(it)) { "key must be base64 of 32 bytes" } }
        val ids = HashSet<String>()
        for (s in servers) {
            require(validText(s.id, 64) && ids.add(s.id)) { "server id '${s.id}' is empty or duplicated" }
            require(validText(s.name, 64)) { "server name" }
            s.country?.let { require(it.length == 2 && it.all { c -> c in 'A'..'Z' }) { "country must be an ISO 3166 alpha-2 code" } }
            require(validHost(s.host)) { "server host '${s.host}'" }
            require(s.wg != null || s.nqx != null) { "server '${s.name}' has no transports" }
            s.wg?.let { wg ->
                require(validPort(wg.port) && wg.altPorts.size <= 8 && wg.altPorts.all(::validPort)) { "WireGuard port" }
                require(isKey32(wg.publicKey)) { "WireGuard public key" }
                require(wg.ipv4 != null || wg.ipv6 != null) { "WireGuard endpoint without tunnel address" }
                require(wg.ipv4 == null || isCidr(wg.ipv4, v6 = false)) { "WireGuard IPv4 address" }
                require(wg.ipv6 == null || isCidr(wg.ipv6, v6 = true)) { "WireGuard IPv6 address" }
                require(wg.mtu in 1280..1500) { "WireGuard MTU must be 1280..=1500" }
                require(wg.gateway == null || isIpLiteral(wg.gateway)) { "WireGuard gateway" }
            }
            s.nqx?.let { nqx ->
                require(nqx.quicPort != null || nqx.tlsPort != null) { "NQX endpoint without ports" }
                require((nqx.quicPort == null || validPort(nqx.quicPort)) && (nqx.tlsPort == null || validPort(nqx.tlsPort))) { "NQX port" }
                require(nqx.pins.size in 1..4) { "NQX endpoint needs 1..=4 key pins" }
                require(nqx.pins.all { p -> p.length == 64 && p.all { it in '0'..'9' || it in 'a'..'f' } }) { "NQX pin must be 64 lowercase hex characters" }
            }
        }
    }

    private fun require(ok: Boolean, what: () -> String) {
        if (!ok) throw ProfileException("invalid profile: ${what()}")
    }

    fun toJson(): String = json.encodeToString(serializer(), this)

    fun toLink(): String = LINK_PREFIX + Base64.getUrlEncoder().withoutPadding().encodeToString(toJson().toByteArray())

    companion object {
        const val VERSION = 1
        const val LINK_PREFIX = "nyqorix://import/"
        const val MAX_SERVERS = 32
        const val MAX_DNS = 4
        const val MAX_INPUT = 16 * 1024

        // Unknown fields are ignored (forward compatibility); breaking changes bump `v`.
        private val json = Json { ignoreUnknownKeys = true; explicitNulls = false; encodeDefaults = true }

        /** Parses a link (`nyqorix://import/…`), raw JSON or file contents. */
        fun parse(input: String): Profile {
            val t = input.trim()
            if (t.length > MAX_INPUT) throw ProfileException("profile is too large")
            val text = when {
                t.startsWith("{") -> t
                t.startsWith(LINK_PREFIX) -> try {
                    String(Base64.getUrlDecoder().decode(t.removePrefix(LINK_PREFIX).trimEnd('=')), Charsets.UTF_8)
                } catch (e: IllegalArgumentException) {
                    throw ProfileException("profile data is not valid base64")
                }
                else -> throw ProfileException("not a Nyqorix VPN profile link")
            }
            // Check the version first so that a newer profile gives a clear message.
            val version = try {
                Json.parseToJsonElement(text).jsonObject["v"]?.jsonPrimitive?.int} catch (e: Exception) {
                throw ProfileException("profile JSON is invalid: ${clean(e)}")
            }
            if (version != VERSION) throw ProfileException("profile version $version is not supported (supported: $VERSION); update the app")
            val p = try {
                json.decodeFromString(serializer(), text)} catch (e: SerializationException) {
                throw ProfileException("profile JSON is invalid: ${clean(e)}")
            } catch (e: IllegalArgumentException) {
                throw ProfileException("profile JSON is invalid: ${clean(e)}")
            }
            p.validate()
            return p
        }

        /** Parser messages can quote the input (which holds private keys): keep only the reason. */
        private fun clean(e: Exception): String =
            (e.message ?: e.javaClass.simpleName).substringBefore("JSON input:").trim().take(200)

        private fun validText(s: String, max: Int) = s.isNotEmpty() && s.toByteArray().size <= max && s.none { it.isISOControl() }
        private fun validPort(p: Int) = p in 1..65535

        fun isKey32(s: String): Boolean = try {
            Base64.getDecoder().decode(s.trim()).size == 32
        } catch (e: IllegalArgumentException) {
            false
        }

        fun isIpLiteral(s: String): Boolean = isIpv4(s) || isIpv6(s)

        private fun isIpv4(s: String): Boolean {
            val parts = s.split('.')
            return parts.size == 4 && parts.all { p -> p.isNotEmpty() && p.length <= 3 && p.all(Char::isDigit) && p.toInt() <= 255 && (p == "0" || !p.startsWith("0")) }
        }

        private fun isIpv6(s: String): Boolean {
            if (!s.contains(':') || s.length > 45) return false
            if (!s.all { it.isDigit() || it in 'a'..'f' || it in 'A'..'F' || it == ':' || it == '.' }) return false
            val doubleColons = s.windowed(2).count { it == "::" }
            if (doubleColons > 1) return false
            val groups = s.split(':')
            return groups.size in 3..8 || (doubleColons == 1 && groups.size <= 9)
        }

        fun isCidr(s: String, v6: Boolean): Boolean {
            val parts = s.split('/')
            if (parts.size != 2 || parts[1].isEmpty() || !parts[1].all(Char::isDigit) || parts[1].length > 3) return false
            val len = parts[1].toInt()
            return if (v6) isIpv6(parts[0]) && len <= 128 else isIpv4(parts[0]) && len <= 32
        }

        /** IPv4/IPv6 literal or RFC 1123 host name. */
        fun validHost(h: String): Boolean {
            if (isIpLiteral(h)) return true
            return h.length <= 253 && h.split('.').all { l ->
                l.isNotEmpty() && l.length <= 63 && l.all { it.isLetterOrDigit() && it.code < 128 || it == '-' } &&
                    !l.startsWith('-') && !l.endsWith('-')
            }
        }
    }
}
