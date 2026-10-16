package com.nyqorix.core.netadapt

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

/** Mirror of `common/netadapt/src/failure.rs`. */
@Serializable
enum class FailureKind {
    @SerialName("timeout") TIMEOUT,
    @SerialName("network_unreachable") NETWORK_UNREACHABLE,
    @SerialName("dns_failure") DNS_FAILURE,
    @SerialName("refused") REFUSED,
    @SerialName("interrupted") INTERRUPTED,
    @SerialName("path_mtu") PATH_MTU,
    @SerialName("reset") RESET,
    @SerialName("idle_timeout") IDLE_TIMEOUT,
    @SerialName("rate_limited") RATE_LIMITED,
    @SerialName("server_full") SERVER_FULL,
    @SerialName("server_shutdown") SERVER_SHUTDOWN,
    @SerialName("session_expired") SESSION_EXPIRED,
    @SerialName("internal_error") INTERNAL_ERROR,
    @SerialName("pin_mismatch") PIN_MISMATCH,
    @SerialName("auth_failed") AUTH_FAILED,
    @SerialName("revoked") REVOKED,
    /** Device suspended: subscription not active (`SUBSCRIPTION_INACTIVE`). Renewing restores access with the same profile. */
    @SerialName("subscription_inactive") SUBSCRIPTION_INACTIVE,
    @SerialName("incompatible") INCOMPATIBLE,
    @SerialName("protocol_error") PROTOCOL_ERROR,
    @SerialName("replaced") REPLACED,
    @SerialName("provisioning") PROVISIONING,
    @SerialName("policy_denied") POLICY_DENIED,
    @SerialName("local_error") LOCAL_ERROR;

    val scope: Scope
        get() = when (this) {
            TIMEOUT, NETWORK_UNREACHABLE, DNS_FAILURE, REFUSED, INTERRUPTED, PATH_MTU, RESET, IDLE_TIMEOUT -> Scope.PATH
            RATE_LIMITED, SERVER_FULL, SERVER_SHUTDOWN, SESSION_EXPIRED, INTERNAL_ERROR, PROTOCOL_ERROR, PROVISIONING -> Scope.SERVER_TRANSIENT
            PIN_MISMATCH, INCOMPATIBLE, POLICY_DENIED -> Scope.SERVER_PERMANENT
            AUTH_FAILED, REVOKED, SUBSCRIPTION_INACTIVE, REPLACED -> Scope.ACCOUNT
            LOCAL_ERROR -> Scope.LOCAL
        }

    val isPermanent: Boolean
        get() = scope == Scope.SERVER_PERMANENT || scope == Scope.ACCOUNT || scope == Scope.LOCAL

    companion object {
        /** Same identifier table as the Rust implementation. */
        fun fromIdentifier(id: String): FailureKind = when (id) {
            "timeout", "handshake_timeout", "HELLO_TIMEOUT" -> TIMEOUT
            "network", "unreachable" -> NETWORK_UNREACHABLE
            "dns" -> DNS_FAILURE
            "refused" -> REFUSED
            "interrupted" -> INTERRUPTED
            "reset" -> RESET
            "idle_timeout", "IDLE_TIMEOUT" -> IDLE_TIMEOUT
            "RATE_LIMITED" -> RATE_LIMITED
            "SERVER_FULL" -> SERVER_FULL
            "SERVER_SHUTDOWN" -> SERVER_SHUTDOWN
            "SESSION_EXPIRED" -> SESSION_EXPIRED
            "INTERNAL_ERROR" -> INTERNAL_ERROR
            "path_mtu", "MTU_TOO_SMALL" -> PATH_MTU
            "pin_mismatch" -> PIN_MISMATCH
            "AUTH_FAILED", "ADDRESS_UNAVAILABLE" -> AUTH_FAILED
            "DEVICE_REVOKED" -> REVOKED
            "subscription_inactive", "SUBSCRIPTION_INACTIVE" -> SUBSCRIPTION_INACTIVE
            "incompatible", "UNSUPPORTED_REVISION", "UNSUPPORTED_CRITICAL_FIELD" -> INCOMPATIBLE
            "SESSION_REPLACED" -> REPLACED
            "provisioning" -> PROVISIONING
            "policy" -> POLICY_DENIED
            "config", "tun" -> LOCAL_ERROR
            else -> PROTOCOL_ERROR
        }
    }
}

enum class Scope { PATH, SERVER_TRANSIENT, SERVER_PERMANENT, ACCOUNT, LOCAL }

/** Seconds after issuance during which "unknown device" means "not synchronised yet". */
const val PROVISIONING_GRACE_S = 180L

/** Mirror of `classify_auth_failure` in Rust. */
fun classifyAuthFailure(kind: FailureKind, profileIssuedAt: Long, nowSecs: Long): FailureKind =
    if (kind == FailureKind.AUTH_FAILED && nowSecs - profileIssuedAt < PROVISIONING_GRACE_S) FailureKind.PROVISIONING else kind
