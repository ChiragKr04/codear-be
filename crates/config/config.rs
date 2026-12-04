//! Per-project config, read from `.agentcli/config.toml` in the repo:
//!
//! ```toml
//! test_command = "python -m pytest -q"
//! ```
//!
//! The model can read this folder but never write it (`sandbox::PROTECTED`),
//! so it cannot swap the test command for one that always passes. What the
//! config says reaches the model through `mode::system_prompt`.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

/// Where the config lives, relative to the repo root.
pub const CONFIG_PATH: &str = ".agentcli/config.toml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// The command that runs the project's tests, e.g. `cargo test`.
    pub test_command: Option<String>,
}

impl ProjectConfig {
    /// Reads `CONFIG_PATH` under `root`. A missing file is an empty config;
    /// a file that does not parse, or has a key we do not know (likely a
    /// typo), is an error naming the file.
    pub fn load(root: &Path) -> Result<Self, String> {
        let path = root.join(CONFIG_PATH);
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut config: Self = toml::from_str(text).map_err(|e| e.to_string().trim_end().to_string())?;
        // A blank command is the same as none.
        config.test_command = config.test_command.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        Ok(config)
    }
}

#[cfg(test)]
#[path = "tests/config_tests.rs"]
mod tests;
