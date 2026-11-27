//! Minecraft façade for native code running inside a Java 21 JVM on Windows x64.
//!
//! Built exclusively on [`jvm_link`] for JVM discovery and JNI scopes. Public APIs
//! expose owned Rust values only (no JNI handles or obfuscated names).

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
compile_error!("mc-bridge targets Windows x64 only.");

mod error;
mod session;

pub use error::{BridgeError, Result};
pub use session::{Bridge, Session, SessionState};
