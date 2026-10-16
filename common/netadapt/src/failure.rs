//! Failure classification (docs/NETWORK_ADAPTATION.md §2).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// No answer at all (packets dropped somewhere, server down).
    Timeout,
    /// The OS reports no route / network unreachable.
    NetworkUnreachable,
    /// The server host name could not be resolved.
    DnsFailure,
    /// Connection actively refused (TCP RST / QUIC CONNECTION_REFUSED).
    Refused,
    /// Connection started but was cut during setup.
    Interrupted,
    /// The path does not carry full-size tunnel packets on this transport.
    PathMtu,
    /// Established session lost its state on the server (e.g. restart).
    Reset,
    /// Established session saw no traffic for the idle timeout.
    IdleTimeout,
    RateLimited,
    ServerFull,
    ServerShutdown,
    SessionExpired,
    InternalError,
    /// Server key does not match the profile pin.
    PinMismatch,
    AuthFailed,
    Revoked,
    /// The device is suspended because its subscription is not active
    /// (`SUBSCRIPTION_INACTIVE`). Renewing restores access with the same
    /// profile; retrying before that cannot help.
    SubscriptionInactive,
    Incompatible,
    ProtocolError,
    /// Another device with the same profile took over the session.
    Replaced,
    /// The server does not know the device *yet*: the profile was issued
    /// moments ago and nodes have not synchronised (retry shortly).
    Provisioning,
    /// Transport not allowed by the profile policy.
    PolicyDenied,
    LocalError,
}

/// What a failure means for the reconnect logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// This transport/path does not work on this network: try another
    /// transport or server; retry this one after backoff or a network change.
    Path,
    /// The server is temporarily unable to serve: wait (`retry_after`), or
    /// try another server.
    ServerTransient,
    /// The server will not accept this device; other transports to the same
    /// server will fail the same way. Do not retry automatically.
    ServerPermanent,
    /// The device's access is gone everywhere; stop and tell the user.
    Account,
    /// Problem on this device.
    Local,
}

impl FailureKind {
    pub fn scope(self) -> Scope {
        use FailureKind::*;
        match self {
            Timeout | NetworkUnreachable | DnsFailure | Refused | Interrupted | PathMtu | Reset
            | IdleTimeout => Scope::Path,
            RateLimited | ServerFull | ServerShutdown | SessionExpired | InternalError
            | ProtocolError | Provisioning => Scope::ServerTransient,
            PinMismatch | Incompatible | PolicyDenied => Scope::ServerPermanent,
            AuthFailed | Revoked | SubscriptionInactive | Replaced => Scope::Account,
            LocalError => Scope::Local,
        }
    }

    pub fn is_permanent(self) -> bool {
        matches!(
            self.scope(),
            Scope::ServerPermanent | Scope::Account | Scope::Local
        )
    }

    /// Maps the stable identifiers produced by transports (`ConnectError::kind`,
    /// NQX error-code names, WireGuard supervisor events) to a kind.
    pub fn from_identifier(id: &str) -> FailureKind {
        use FailureKind::*;
        match id {
            "timeout" | "handshake_timeout" | "HELLO_TIMEOUT" => Timeout,
            "network" | "unreachable" => NetworkUnreachable,
            "dns" => DnsFailure,
            "refused" => Refused,
            "interrupted" => Interrupted,
            "reset" => Reset,
            "idle_timeout" | "IDLE_TIMEOUT" => IdleTimeout,
            "RATE_LIMITED" => RateLimited,
            "SERVER_FULL" => ServerFull,
            "SERVER_SHUTDOWN" => ServerShutdown,
            "SESSION_EXPIRED" => SessionExpired,
            "INTERNAL_ERROR" => InternalError,
            "path_mtu" | "MTU_TOO_SMALL" => PathMtu,
            "pin_mismatch" => PinMismatch,
            "AUTH_FAILED" | "ADDRESS_UNAVAILABLE" => AuthFailed,
            "DEVICE_REVOKED" => Revoked,
            "subscription_inactive" | "SUBSCRIPTION_INACTIVE" => SubscriptionInactive,
            "incompatible" | "UNSUPPORTED_REVISION" | "UNSUPPORTED_CRITICAL_FIELD" => Incompatible,
            "SESSION_REPLACED" => Replaced,
            "provisioning" => Provisioning,
            "policy" => PolicyDenied,
            "config" | "tun" => LocalError,
            _ => ProtocolError,
        }
    }
}

/// Seconds after profile issuance during which "unknown device" means
/// "nodes have not synchronised yet" rather than "not registered".
pub const PROVISIONING_GRACE_S: u64 = 180;

/// Refines AUTH_FAILED using the profile's issue time (both in Unix seconds).
pub fn classify_auth_failure(kind: FailureKind, profile_issued_at: u64, now: u64) -> FailureKind {
    if kind == FailureKind::AuthFailed
        && now.saturating_sub(profile_issued_at) < PROVISIONING_GRACE_S
    {
        FailureKind::Provisioning
    } else {
        kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_map_to_expected_scopes() {
        assert_eq!(FailureKind::from_identifier("timeout").scope(), Scope::Path);
        assert_eq!(
            FailureKind::from_identifier("DEVICE_REVOKED").scope(),
            Scope::Account
        );
        assert_eq!(
            FailureKind::from_identifier("pin_mismatch").scope(),
            Scope::ServerPermanent
        );
        assert_eq!(
            FailureKind::from_identifier("SERVER_FULL").scope(),
            Scope::ServerTransient
        );
        assert_eq!(
            FailureKind::from_identifier("something new"),
            FailureKind::ProtocolError
        );
        assert!(FailureKind::Revoked.is_permanent());
        for id in ["SUBSCRIPTION_INACTIVE", "subscription_inactive"] {
            let k = FailureKind::from_identifier(id);
            assert_eq!(k, FailureKind::SubscriptionInactive);
            assert_eq!(k.scope(), Scope::Account);
            assert!(k.is_permanent());
        }
        assert_eq!(
            classify_auth_failure(FailureKind::AuthFailed, 1000, 1010),
            FailureKind::Provisioning
        );
        assert_eq!(
            classify_auth_failure(FailureKind::AuthFailed, 1000, 2000),
            FailureKind::AuthFailed
        );
        assert_eq!(
            classify_auth_failure(FailureKind::Timeout, 1000, 1010),
            FailureKind::Timeout
        );
        assert!(!FailureKind::Provisioning.is_permanent());
        assert!(!FailureKind::Timeout.is_permanent());
    }
}
