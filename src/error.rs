use std::fmt;

/// Result alias for mc-bridge operations.
pub type Result<T> = std::result::Result<T, BridgeError>;

/// Public error type for mc-bridge. Contains owned Rust values only (no JNI handles).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BridgeError {
    /// Session is closed, closing, or was never opened.
    Disconnected,
    /// Java exception converted to its class name and optional message.
    Java {
        class: String,
        message: Option<String>,
    },
    /// Host JVM connection, scope, or cleanup failure reported by `jvm-link`.
    Jvm { message: String },
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("session is disconnected"),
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

impl std::error::Error for BridgeError {}
