//! Loads modules, keeps their enabled state and dispatches hook calls.

use futures_util::future::join_all;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};

use super::{
    builtin::{self, BuiltinEnv},
    manifest::{self, ManifestKind},
    process::{ProcessModule, ProcessRuntime},
    types::{
        Capability, ContextReply, ContextRequest, Module, ModuleError, ModuleInfo, ModuleState,
        ProgressSink,
    },
};
use crate::db::Db;

/// Upper bound for a built-in context hook (process modules use their own).
const BUILTIN_CONTEXT_TIMEOUT: Duration = Duration::from_secs(30);

struct Entry {
    module: Arc<dyn Module>,
    enabled: AtomicBool,
    directory: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct ModuleStatus {
    #[serde(flatten)]
    pub info: ModuleInfo,
    pub enabled: bool,
    pub state: ModuleState,
    pub directory: Option<String>,
}

#[derive(Clone)]
pub struct RegistryOptions {
    pub modules_dir: PathBuf,
    pub runtime: ProcessRuntime,
    pub builtin: BuiltinEnv,
}

pub struct Registry {
    db: Db,
    options: RegistryOptions,
    entries: RwLock<Vec<Arc<Entry>>>,
    problems: RwLock<Vec<String>>,
}

impl Registry {
    pub async fn load(db: Db, options: RegistryOptions) -> Self {
        let registry = Self {
            db,
            options,
            entries: RwLock::new(Vec::new()),
            problems: RwLock::new(Vec::new()),
        };
        registry.reload().await;
        registry
    }

    fn snapshot(&self) -> Vec<Arc<Entry>> {
        self.entries.read().map(|e| e.clone()).unwrap_or_default()
    }

    /// Rescans the modules directory. Running process modules are stopped
    /// and started again on first use.
    pub async fn reload(&self) {
        for entry in self.snapshot() {
            entry.module.shutdown().await;
        }

        let settings = self
            .db
            .load_module_settings()
            .await
            .unwrap_or_else(|error| {
                tracing::error!(%error, "module settings unavailable; using defaults");
                HashMap::new()
            });
        let mut problems = Vec::new();
        let mut overrides = HashMap::new();
        let mut processes = Vec::new();
        for result in manifest::scan(&self.options.modules_dir) {
            match result {
                Ok(m) if m.kind == ManifestKind::Builtin => {
                    overrides.insert(m.name.clone(), m);
                }
                Ok(m) => processes.push(m),
                Err(problem) => problems.push(problem),
            }
        }

        let mut entries = Vec::new();
        let mut names = HashSet::new();
        for name in builtin::NAMES {
            let manifest = overrides.remove(*name);
            match builtin::create(
                name,
                manifest.as_ref().map(|m| &m.config),
                &self.options.builtin,
            ) {
                Ok(Some(module)) => {
                    let default = manifest.as_ref().is_none_or(|m| m.enabled);
                    names.insert(name.to_string());
                    entries.push(Arc::new(Entry {
                        enabled: AtomicBool::new(*settings.get(*name).unwrap_or(&default)),
                        module,
                        directory: manifest.map(|m| m.directory),
                    }));
                }
                Ok(None) => {}
                Err(problem) => problems.push(problem),
            }
        }
        problems.extend(
            overrides
                .keys()
                .map(|name| format!("{name}: no built-in module with this name")),
        );

        for manifest in processes {
            if !names.insert(manifest.name.clone()) {
                problems.push(format!(
                    "{}: a module with this name already exists",
                    manifest.name
                ));
                continue;
            }
            let enabled = *settings.get(&manifest.name).unwrap_or(&manifest.enabled);
            let directory = Some(manifest.directory.clone());
            entries.push(Arc::new(Entry {
                module: Arc::new(ProcessModule::new(manifest, self.options.runtime.clone())),
                enabled: AtomicBool::new(enabled),
                directory,
            }));
        }

        for problem in &problems {
            tracing::warn!(problem = %problem, "module not loaded");
        }
        tracing::info!(
            modules = %entries.iter().map(|e| e.module.info().name.as_str()).collect::<Vec<_>>().join(","),
            "modules loaded"
        );
        if let Ok(mut slot) = self.entries.write() {
            *slot = entries;
        }
        if let Ok(mut slot) = self.problems.write() {
            *slot = problems;
        }
    }

    pub fn list(&self) -> Vec<ModuleStatus> {
        self.snapshot()
            .iter()
            .map(|entry| ModuleStatus {
                info: entry.module.info().clone(),
                enabled: entry.enabled.load(Ordering::Relaxed),
                state: entry.module.state(),
                directory: entry.directory.as_ref().map(|d| d.display().to_string()),
            })
            .collect()
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        self.snapshot()
            .iter()
            .any(|e| e.module.info().name == name && e.enabled.load(Ordering::Relaxed))
    }

    pub fn problems(&self) -> Vec<String> {
        self.problems.read().map(|p| p.clone()).unwrap_or_default()
    }

    /// Returns `Ok(false)` when no module has that name.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<bool, String> {
        let Some(entry) = self
            .snapshot()
            .into_iter()
            .find(|e| e.module.info().name == name)
        else {
            return Ok(false);
        };
        self.db
            .set_module_enabled(name, enabled)
            .await
            .map_err(|e| e.to_string())?;
        entry.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            entry.module.shutdown().await;
        }
        tracing::info!(module = name, enabled, "module toggled");
        Ok(true)
    }

    pub fn enabled_with(&self, capability: Capability) -> Vec<Arc<dyn Module>> {
        self.snapshot()
            .iter()
            .filter(|e| e.enabled.load(Ordering::Relaxed) && e.module.info().has(capability))
            .map(|e| e.module.clone())
            .collect()
    }

    /// The first enabled speech module.
    pub fn speech(&self) -> Option<Arc<dyn Module>> {
        self.enabled_with(Capability::Speech).into_iter().next()
    }

    /// Asks every enabled context module in parallel. A failing module is
    /// logged and skipped; it never fails the chat request.
    pub async fn gather_context(
        &self,
        request: &ContextRequest,
        progress: &ProgressSink,
    ) -> Vec<(String, ContextReply)> {
        let modules = self.enabled_with(Capability::Context);
        let calls = modules.iter().map(|module| async move {
            let name = module.info().name.clone();
            let call = module.context(request, progress);
            let result = if module.info().kind == "builtin" {
                tokio::time::timeout(BUILTIN_CONTEXT_TIMEOUT, call)
                    .await
                    .unwrap_or_else(|_| Err(ModuleError("context hook timed out".into())))
            } else {
                call.await
            };
            (name, result)
        });
        join_all(calls)
            .await
            .into_iter()
            .filter_map(|(name, result)| match result {
                Ok(reply) => Some((name, reply)),
                Err(error) => {
                    tracing::warn!(module = %name, %error, "context module failed");
                    None
                }
            })
            .collect()
    }
}
