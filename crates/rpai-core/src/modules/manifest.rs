//! `module.json` manifests found in the modules directory.
//!
//! A manifest either describes an external process module or adjusts a
//! built-in module (`"kind": "builtin"`) with configuration overrides.

use serde::Deserialize;
use std::path::{Path, PathBuf};

use super::types::Capability;

pub const MANIFEST_FILE: &str = "module.json";
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MAX_TIMEOUT_MS: u64 = 120_000;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ManifestKind {
    Process,
    Builtin,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SandboxSpec {
    /// Allow network access (needed by modules that fetch data).
    #[serde(default)]
    pub network: bool,
    /// Read-only access to `/sys` (sensors, power supply).
    #[serde(default)]
    pub sysfs: bool,
    /// Run without the bubblewrap sandbox. Only honoured when the core
    /// configuration explicitly allows unsandboxed modules.
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub kind: ManifestKind,
    /// Program and arguments, run with the module directory as working
    /// directory. Required for process modules.
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Default enablement; the user's choice stored in the database wins.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub sandbox: SandboxSpec,
    /// Free-form settings passed to the module.
    #[serde(default)]
    pub config: serde_json::Value,
    #[serde(skip)]
    pub directory: PathBuf,
}

fn default_version() -> String {
    "0.0.0".into()
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_MS
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Manifest {
    pub fn load(directory: &Path) -> Result<Self, String> {
        let path = directory.join(MANIFEST_FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut manifest: Manifest =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        manifest.directory = directory.to_path_buf();
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate(&mut self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!(
                "invalid module name {:?} (use lowercase letters, digits, '-' or '_')",
                self.name
            ));
        }
        if self.kind == ManifestKind::Process {
            if self.command.is_empty() || self.command[0].trim().is_empty() {
                return Err(format!(
                    "module {}: process modules need a command",
                    self.name
                ));
            }
            if self.capabilities.is_empty() {
                return Err(format!(
                    "module {}: declare at least one capability",
                    self.name
                ));
            }
        }
        self.timeout_ms = self.timeout_ms.clamp(100, MAX_TIMEOUT_MS);
        Ok(())
    }
}

/// Reads every `*/module.json` below `root`. Invalid manifests are reported
/// and skipped so one broken module cannot prevent the others from loading.
pub fn scan(root: &Path) -> Vec<Result<Manifest, String>> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut directories: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join(MANIFEST_FILE).is_file())
        .collect();
    directories.sort();
    directories.iter().map(|dir| Manifest::load(dir)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, json: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(MANIFEST_FILE), json).unwrap();
    }

    #[test]
    fn scans_and_validates_manifests() {
        let root =
            std::env::temp_dir().join(format!("jarvis-manifest-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        write(
            &root,
            "good",
            r#"{"name":"good","kind":"process","command":["python3","m.py"],"capabilities":["context"],"timeout_ms":999999}"#,
        );
        write(
            &root,
            "nocmd",
            r#"{"name":"nocmd","kind":"process","capabilities":["context"]}"#,
        );
        write(
            &root,
            "badname",
            r#"{"name":"Bad Name","kind":"process","command":["x"],"capabilities":["monitor"]}"#,
        );
        write(
            &root,
            "override",
            r#"{"name":"thermal","kind":"builtin","config":{"reduced_c":80}}"#,
        );
        std::fs::write(root.join("README.md"), "not a module").unwrap();

        let results = scan(&root);
        assert_eq!(results.len(), 4);
        let ok: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(ok.len(), 2);
        let good = ok.iter().find(|m| m.name == "good").unwrap();
        assert_eq!(good.timeout_ms, MAX_TIMEOUT_MS);
        assert!(good.enabled && !good.sandbox.network);
        assert_eq!(
            ok.iter().find(|m| m.name == "thermal").unwrap().config["reduced_c"],
            80
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
