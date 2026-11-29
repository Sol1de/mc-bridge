use mc_mappings::{Launcher, Loader};
use std::fmt;

/// Detected Minecraft runtime environment, as selected in `mc-mappings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub minecraft_version: String,
    pub launcher: Launcher,
    pub loader: Loader,
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Minecraft {} (launcher: {}, loader: {})",
            self.minecraft_version,
            self.launcher.as_str(),
            self.loader.as_str()
        )
    }
}
