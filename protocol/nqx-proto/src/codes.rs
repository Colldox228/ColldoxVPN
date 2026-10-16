//! NQX error codes. Also used as QUIC application close codes (NQX_SPEC.md §9).

use core::fmt;

/// How a client must react to an error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryClass {
    /// Not an error.
    None,
    /// Retry with backoff (respect `RETRY_AFTER_MS` if present).
    Transient,
    /// Do not retry automatically; user or administrator action is required.
    Permanent,
}

macro_rules! error_codes {
    ($( $(#[$doc:meta])* $name:ident = $value:literal, $class:ident, $text:literal; )*) => {
        /// NQX error / close code.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $( $(#[$doc])* $name, )*
            /// A code this implementation does not know. Treated as transient.
            Unknown(u16),
        }

        impl ErrorCode {
            pub fn from_u16(v: u16) -> Self {
                match v {
                    $( $value => ErrorCode::$name, )*
                    other => ErrorCode::Unknown(other),
                }
            }

            pub fn to_u16(self) -> u16 {
                match self {
                    $( ErrorCode::$name => $value, )*
                    ErrorCode::Unknown(v) => v,
                }
            }

            pub fn retry_class(self) -> RetryClass {
                match self {
                    $( ErrorCode::$name => RetryClass::$class, )*
                    ErrorCode::Unknown(_) => RetryClass::Transient,
                }
            }

            /// Stable machine-readable name (used in logs and client UI mapping).
            pub fn name(self) -> &'static str {
                match self {
                    $( ErrorCode::$name => $text, )*
                    ErrorCode::Unknown(_) => "UNKNOWN",
                }
            }
        }
    };
}

error_codes! {
    /// Normal closure.
    NoError = 0x0000, None, "NO_ERROR";
    /// Malformed or out-of-order message.
    ProtocolViolation = 0x0001, Permanent, "PROTOCOL_VIOLATION";
    /// No common protocol revision.
    UnsupportedRevision = 0x0002, Permanent, "UNSUPPORTED_REVISION";
    /// Message contained an unknown field marked critical.
    UnsupportedCriticalField = 0x0003, Permanent, "UNSUPPORTED_CRITICAL_FIELD";
    /// Client credential is not known to this server.
    AuthFailed = 0x0004, Permanent, "AUTH_FAILED";
    /// Client credential was revoked by the administrator.
    DeviceRevoked = 0x0005, Permanent, "DEVICE_REVOKED";
    /// Too many attempts; retry after `RETRY_AFTER_MS`.
    RateLimited = 0x0006, Transient, "RATE_LIMITED";
    /// Server has no free session slots.
    ServerFull = 0x0007, Transient, "SERVER_FULL";
    /// Unexpected server-side failure.
    InternalError = 0x0008, Transient, "INTERNAL_ERROR";
    /// A newer session of the same device took over.
    SessionReplaced = 0x0009, Permanent, "SESSION_REPLACED";
    /// No traffic for longer than the idle timeout.
    IdleTimeout = 0x000A, Transient, "IDLE_TIMEOUT";
    /// Server is shutting down or restarting.
    ServerShutdown = 0x000B, Transient, "SERVER_SHUTDOWN";
    /// CLIENT_HELLO did not arrive in time.
    HelloTimeout = 0x000C, Transient, "HELLO_TIMEOUT";
    /// A message exceeded a size limit.
    MessageTooLarge = 0x000D, Permanent, "MESSAGE_TOO_LARGE";
    /// Server has no tunnel address configured for this device.
    AddressUnavailable = 0x000E, Permanent, "ADDRESS_UNAVAILABLE";
    /// Maximum session lifetime reached; reconnect immediately.
    SessionExpired = 0x000F, Transient, "SESSION_EXPIRED";
    /// Client is disconnecting on purpose.
    ClientShutdown = 0x0010, None, "CLIENT_SHUTDOWN";
    /// Probe session finished.
    ProbeComplete = 0x0011, None, "PROBE_COMPLETE";
    /// Path MTU is below the minimum tunnel MTU.
    MtuTooSmall = 0x0012, Transient, "MTU_TOO_SMALL";
    /// The device is suspended (e.g. its subscription expired). Access comes
    /// back with the same keys once the subscription is renewed; retrying
    /// before that cannot help.
    SubscriptionInactive = 0x0013, Permanent, "SUBSCRIPTION_INACTIVE";
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (0x{:04x})", self.name(), self.to_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_known() {
        for v in 0u16..=0x0013 {
            let c = ErrorCode::from_u16(v);
            assert!(
                !matches!(c, ErrorCode::Unknown(_)),
                "0x{v:04x} must be known"
            );
            assert_eq!(c.to_u16(), v);
        }
        assert_eq!(ErrorCode::from_u16(0x7777), ErrorCode::Unknown(0x7777));
        assert_eq!(
            ErrorCode::Unknown(0x7777).retry_class(),
            RetryClass::Transient
        );
    }

    #[test]
    fn permanent_errors_stop_retry_loops() {
        assert_eq!(
            ErrorCode::DeviceRevoked.retry_class(),
            RetryClass::Permanent
        );
        assert_eq!(ErrorCode::AuthFailed.retry_class(), RetryClass::Permanent);
        assert_eq!(
            ErrorCode::UnsupportedRevision.retry_class(),
            RetryClass::Permanent
        );
        assert_eq!(ErrorCode::ServerFull.retry_class(), RetryClass::Transient);
        assert_eq!(
            ErrorCode::SubscriptionInactive.retry_class(),
            RetryClass::Permanent
        );
    }

    #[test]
    fn subscription_inactive_is_stable() {
        // Wire value and name are part of the protocol (NQX_SPEC.md §9) and
        // of the client failure tables (netadapt, Kotlin): never renumber.
        let c = ErrorCode::from_u16(0x0013);
        assert_eq!(c, ErrorCode::SubscriptionInactive);
        assert_eq!(c.name(), "SUBSCRIPTION_INACTIVE");
        assert_eq!(c.to_string(), "SUBSCRIPTION_INACTIVE (0x0013)");
    }
}
