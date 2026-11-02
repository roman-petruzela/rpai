//! Module system: the core loads modules that provide hooks.
//!
//! - **Built-in modules** (Rust) ship with the core: `search`, `voice`,
//!   `thermal`, `power`, `resources`.
//! - **Process modules** live in the modules directory, each with a
//!   `module.json` manifest, and can be written in any language. They run in
//!   a sandbox and talk JSON Lines over stdio (see `docs/MODULES.md`).
//!
//! Hooks: `context` (reference material for a chat turn), `speech` (text to
//! WAV) and `monitor` (device health, turned into a power level by the
//! governor). The core never hands a module its database, memory or keys.

pub mod builtin;
mod governor;
mod manifest;
mod process;
pub mod registry;
pub mod types;

pub use governor::{Governor, GovernorState};
pub use process::ProcessRuntime;
pub use registry::{Registry, RegistryOptions};
pub use types::{ContextRequest, ContextSection, PowerLevel, Progress, Source};
