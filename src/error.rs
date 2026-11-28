use crate::Environment;
use std::fmt;

/// Result alias for mc-bridge operations.
pub type Result<T> = std::result::Result<T, BridgeError>;

/// Public error type for mc-bridge. Contains owned Rust values only (no JNI handles).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BridgeError {
    /// Session is closed, closing, or was never opened.
    Disconnected,
    /// An argument violates the operation's contract.
    InvalidArgument {
        argument: &'static str,
        reason: &'static str,
    },
    /// The game thread could not accept or start the operation.
    GameThreadUnavailable,
    /// The operation was cancelled before starting (for example by `Session::disconnect`).
    Cancelled,
    /// Running environment is unsupported, ambiguous, or failed bootstrap proof.
    UnsupportedEnvironment {
        detected: Option<Environment>,
        reason: String,
    },
    /// `mc-mappings` resolution failure for a semantic identifier.
    Mapping {
        symbol: String,
        source: mc_mappings::ResolveError,
    },
    /// Java exception converted to its class name and optional message.
    Java {
        class: String,
        message: Option<String>,
    },
    /// Host JVM connection, scope, or cleanup failure reported by `jvm-link`.
    Jvm { message: String },
}

impl BridgeError {
    pub(crate) const fn invalid(argument: &'static str, reason: &'static str) -> Self {
        Self::InvalidArgument { argument, reason }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("session is disconnected"),
            Self::InvalidArgument { argument, reason } => write!(f, "invalid {argument}: {reason}"),
            Self::GameThreadUnavailable => f.write_str("game thread unavailable"),
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::UnsupportedEnvironment {
                detected: Some(env),
                reason,
            } => write!(f, "unsupported environment ({env}): {reason}"),
            Self::UnsupportedEnvironment {
                detected: None,
                reason,
            } => write!(f, "unsupported environment: {reason}"),
            Self::Mapping { symbol, source } => {
                write!(f, "mapping error for {symbol}: {source}")
            }
            Self::Java {
                class,
                message: Some(message),
            } => write!(f, "Java exception {class}: {message}"),
            Self::Java {
                class,
                message: None,
            } => write!(f, "Java exception {class}"),
            Self::Jvm { message } => write!(f, "JVM bridge error: {message}"),
        }
    }
}

impl std::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mapping { source, .. } => Some(source),
            _ => None,
        }
    }
}
