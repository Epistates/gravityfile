//! Plugin runtime trait and manager.
//!
//! This module defines the language-agnostic [`PluginRuntime`] trait that
//! all scripting language implementations must satisfy.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use indexmap::IndexMap;

/// All hook names recognized by the plugin system.
///
/// This is the single source of truth used by both `discover_plugins` and
/// `load_plugin` when collecting the hooks a plugin implements.
pub(crate) const HOOK_NAMES: &[&str] = &[
    "on_navigate",
    "on_scan_start",
    "on_scan_complete",
    "on_scan_error",
    "on_delete_start",
    "on_delete_complete",
    "on_copy_complete",
    "on_move_complete",
    "on_rename_complete",
    "on_duplicates_found",
    "on_age_analysis_complete",
    "on_startup",
    "on_shutdown",
];

use tokio_util::sync::CancellationToken;

use crate::config::{PluginConfig, PluginMetadata};
use crate::hooks::{Hook, HookContext, HookResult};
use crate::sandbox::SandboxConfig;
use crate::types::{PluginError, PluginKind, PluginResult, Value};

/// Bound source loading independently of VM limits: source strings are allocated
/// by Rust before either scripting engine can enforce its own memory budget.
pub(crate) fn read_plugin_source(path: &Path) -> PluginResult<String> {
    read_regular_utf8(path, 1024 * 1024, "plugin source")
}

fn read_plugin_manifest(path: &Path) -> PluginResult<PluginMetadata> {
    let content = read_regular_utf8(path, 64 * 1024, "plugin manifest")?;
    toml::from_str(&content).map_err(|error| PluginError::ConfigError {
        message: error.to_string(),
    })
}

fn read_regular_utf8(path: &Path, limit: u64, kind: &str) -> PluginResult<String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(PluginError::LoadError {
            name: path.display().to_string(),
            message: format!("{kind} must be a regular UTF-8 file of at most {limit} bytes"),
        });
    }
    let mut source = String::new();
    file.take(limit + 1).read_to_string(&mut source)?;
    if source.len() as u64 > limit {
        return Err(PluginError::LoadError {
            name: path.display().to_string(),
            message: format!("{kind} grew beyond {limit} bytes"),
        });
    }
    Ok(source)
}

/// A handle to a loaded plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PluginHandle(pub(crate) usize);

impl PluginHandle {
    /// Create a new plugin handle.
    pub(crate) fn new(id: usize) -> Self {
        Self(id)
    }

    /// Get the raw ID.
    pub fn id(&self) -> usize {
        self.0
    }
}

/// Type alias for boxed futures returned by async plugin methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Trait that all plugin runtime implementations must satisfy.
///
/// Implemented by the in-process Lua engine and by the worker-process
/// runtime that hosts it.
pub trait PluginRuntime: Send + Sync {
    /// Get the name of this runtime (e.g. "lua").
    fn name(&self) -> &'static str;

    /// Get the file extensions this runtime handles (e.g., [".lua"]).
    fn file_extensions(&self) -> &'static [&'static str];

    /// Initialize the runtime with configuration.
    fn init(&mut self, config: &PluginConfig) -> PluginResult<()>;

    /// Load a plugin from a file path.
    ///
    /// Returns a handle that can be used to interact with the plugin.
    fn load_plugin(&mut self, id: &str, source: &Path) -> PluginResult<PluginHandle>;

    /// Load a plugin under its own limits: the files it may read, its time
    /// budget and its memory.
    ///
    /// The default ignores `sandbox` and loads with the runtime's defaults;
    /// runtimes that can enforce per-plugin limits override it.
    fn load_plugin_sandboxed(
        &mut self,
        id: &str,
        source: &Path,
        sandbox: &SandboxConfig,
    ) -> PluginResult<PluginHandle> {
        let _ = sandbox;
        self.load_plugin(id, source)
    }

    /// Load a plugin without blocking the calling task.
    ///
    /// Loading can take seconds (a worker process is started, and the plugin's
    /// top-level code runs), so a host on an async executor uses this rather
    /// than [`load_plugin`](Self::load_plugin). The default simply loads inline.
    fn load_plugin_async<'a>(
        &'a mut self,
        id: &'a str,
        source: &'a Path,
        sandbox: Option<&'a SandboxConfig>,
    ) -> BoxFuture<'a, PluginResult<PluginHandle>> {
        Box::pin(async move {
            match sandbox {
                Some(sandbox) => self.load_plugin_sandboxed(id, source, sandbox),
                None => self.load_plugin(id, source),
            }
        })
    }

    /// Restart a plugin whose worker died or was given up on, from its source.
    /// Plugin state is lost. The default does not support it.
    fn reload_plugin(&mut self, handle: PluginHandle) -> PluginResult<()> {
        let _ = handle;
        Err(PluginError::ConfigError {
            message: format!("the {} runtime cannot reload plugins", self.name()),
        })
    }

    /// Unload a previously loaded plugin.
    fn unload_plugin(&mut self, handle: PluginHandle) -> PluginResult<()>;

    /// Get metadata about a loaded plugin.
    fn get_metadata(&self, handle: PluginHandle) -> Option<&PluginMetadata>;

    /// Check if a plugin implements a specific hook.
    fn has_hook(&self, handle: PluginHandle, hook_name: &str) -> bool;

    /// Call a hook on a plugin synchronously.
    ///
    /// Used for hooks that must complete immediately (e.g., render hooks).
    fn call_hook_sync(
        &self,
        handle: PluginHandle,
        hook: &Hook,
        ctx: &HookContext,
    ) -> PluginResult<HookResult>;

    /// Call a hook on a plugin asynchronously.
    ///
    /// Used for hooks that may take time (e.g., scan complete hooks).
    fn call_hook_async<'a>(
        &'a self,
        handle: PluginHandle,
        hook: &'a Hook,
        ctx: &'a HookContext,
    ) -> BoxFuture<'a, PluginResult<HookResult>>;

    /// Call an arbitrary method on a plugin.
    fn call_method<'a>(
        &'a self,
        handle: PluginHandle,
        method: &'a str,
        args: Vec<Value>,
    ) -> BoxFuture<'a, PluginResult<Value>>;

    /// Create an isolated context for running async plugin code.
    ///
    /// Isolated contexts have limited API access and their own Lua state,
    /// making them safe to run in background tasks.
    fn create_isolated_context(
        &self,
        sandbox: &SandboxConfig,
    ) -> PluginResult<Box<dyn IsolatedContext>>;

    /// Get the list of loaded plugin handles.
    fn loaded_plugins(&self) -> Vec<PluginHandle>;

    /// Shutdown the runtime and cleanup resources.
    fn shutdown(&mut self) -> PluginResult<()>;
}

/// An isolated execution context for running plugin code safely.
///
/// Isolated contexts are used for async plugins (previewers, analyzers) that
/// run in background tasks. They have:
/// - Their own script state (not shared with main runtime)
/// - Limited API access (no UI modification)
/// - Cancellation support
/// - Resource limits
pub trait IsolatedContext: Send {
    /// Execute a chunk of code in this isolated context.
    fn execute<'a>(
        &'a self,
        code: &'a [u8],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, PluginResult<Value>>;

    /// Execute a named function with arguments.
    fn call_function<'a>(
        &'a self,
        name: &'a str,
        args: Vec<Value>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, PluginResult<Value>>;

    /// Set a global variable in this context.
    fn set_global(&mut self, name: &str, value: Value) -> PluginResult<()>;

    /// Get a global variable from this context.
    fn get_global(&self, name: &str) -> PluginResult<Value>;
}

/// Information about a loaded plugin.
#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    /// Manager-global handle for this plugin (unique across all runtimes).
    pub handle: PluginHandle,

    /// Runtime-local handle, used to call back into the owning runtime.
    /// Distinct from `handle` because each runtime numbers its plugins from 0,
    /// so two runtimes can hand out the same local handle.
    pub(crate) runtime_handle: PluginHandle,

    /// Plugin ID (usually directory name).
    pub id: String,

    /// Plugin metadata from plugin.toml.
    pub metadata: PluginMetadata,

    /// Path to the plugin directory.
    pub path: std::path::PathBuf,

    /// Hooks this plugin implements.
    pub hooks: Vec<String>,
}

/// Manager for all plugin runtimes and loaded plugins.
pub struct PluginManager {
    /// Available runtimes keyed by name.
    runtimes: IndexMap<String, Box<dyn PluginRuntime>>,

    /// Loaded plugins keyed by handle, insertion-ordered for deterministic dispatch.
    plugins: IndexMap<PluginHandle, LoadedPlugin>,

    /// Plugin config.
    config: PluginConfig,

    /// Next manager-global plugin handle ID.
    next_handle: usize,

    /// Plugins the last discovery could not load.
    failures: Vec<LoadFailure>,
}

/// A plugin that was found but could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailure {
    /// The plugin directory or script.
    pub path: std::path::PathBuf,
    /// The plugin's name, when it could be determined.
    pub plugin: Option<String>,
    /// Why it failed.
    pub error: String,
}

impl LoadFailure {
    fn new(path: &Path, error: &PluginError) -> Self {
        Self {
            path: path.to_path_buf(),
            plugin: None,
            error: error.to_string(),
        }
    }

    /// A one-line description for a status line, such as
    /// `guard: Failed to load plugin 'guard': ...`.
    pub fn summary(&self) -> String {
        let name = self.plugin.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        });
        format!("{name}: {}", self.error)
    }
}

/// What a discovery found.
#[derive(Debug, Default)]
pub struct Discovery {
    /// The plugins that loaded, in load order.
    pub loaded: Vec<LoadedPlugin>,
    /// The plugins that could not.
    pub failed: Vec<LoadFailure>,
}

/// A plugin ready to hand to its runtime.
struct Prepared {
    metadata: PluginMetadata,
    entry_file: std::path::PathBuf,
    sandbox: SandboxConfig,
}

/// Why a plugin was not loaded.
enum Refusal {
    /// The configuration turns it off; not a failure.
    Disabled(String),
    Failed(PluginError),
}

impl From<PluginError> for Refusal {
    fn from(error: PluginError) -> Self {
        Self::Failed(error)
    }
}

impl Refusal {
    fn into_error(self) -> PluginError {
        match self {
            Self::Disabled(name) => PluginError::ConfigError {
                message: format!("Plugin '{name}' is disabled"),
            },
            Self::Failed(error) => error,
        }
    }
}

/// Whether version `current` is at least `minimum`. Both are dotted numbers
/// such as `0.4` or `1.2.3`; a pre-release or build suffix is ignored.
fn version_at_least(current: &str, minimum: &str) -> PluginResult<bool> {
    fn parse(text: &str) -> Option<[u64; 3]> {
        let core = text.trim().trim_start_matches('v');
        let core = core.split(['-', '+']).next()?;
        let mut parts = [0u64; 3];
        let mut count = 0;
        for part in core.split('.') {
            *parts.get_mut(count)? = part.parse().ok()?;
            count += 1;
        }
        (count > 0).then_some(parts)
    }
    match (parse(current), parse(minimum)) {
        (Some(current), Some(minimum)) => Ok(current >= minimum),
        _ => Err(PluginError::ConfigError {
            message: format!("'{minimum}' is not a version such as 0.4 or 1.2.3"),
        }),
    }
}

impl PluginManager {
    /// Validate a plugin name against the allowed character set.
    ///
    /// Names must be 1–64 characters long and match `[a-zA-Z0-9_-]+`.
    fn validate_plugin_name(name: &str) -> PluginResult<()> {
        if name.is_empty() || name.len() > 64 {
            return Err(PluginError::ConfigError {
                message: format!("Plugin name '{}' must be 1–64 characters long", name),
            });
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(PluginError::ConfigError {
                message: format!(
                    "Plugin name '{}' contains invalid characters (allowed: [a-zA-Z0-9_-])",
                    name
                ),
            });
        }
        Ok(())
    }

    /// Create a new plugin manager with the given configuration.
    pub fn new(config: PluginConfig) -> Self {
        Self {
            runtimes: IndexMap::new(),
            plugins: IndexMap::new(),
            config,
            next_handle: 0,
            failures: Vec::new(),
        }
    }

    fn validate_load_policy(&self, name: &str) -> PluginResult<()> {
        if self.config.is_disabled(name) {
            return Err(PluginError::ConfigError {
                message: format!("Plugin '{name}' is disabled"),
            });
        }
        if self.plugins.values().any(|plugin| plugin.id == name) {
            return Err(PluginError::ConfigError {
                message: format!("Plugin '{name}' is already loaded"),
            });
        }
        Ok(())
    }

    /// Allocate a fresh manager-global plugin handle.
    fn alloc_handle(&mut self) -> PluginHandle {
        let handle = PluginHandle(self.next_handle);
        self.next_handle += 1;
        handle
    }

    /// Register a plugin runtime.
    pub fn register_runtime(&mut self, runtime: Box<dyn PluginRuntime>) -> PluginResult<()> {
        let name = runtime.name().to_string();
        if self.runtimes.contains_key(&name) {
            return Err(PluginError::ConfigError {
                message: format!("Runtime '{name}' is already registered"),
            });
        }
        self.runtimes.insert(name, runtime);
        Ok(())
    }

    /// Get a runtime by name.
    pub fn get_runtime(&self, name: &str) -> Option<&dyn PluginRuntime> {
        self.runtimes.get(name).map(|r| r.as_ref())
    }

    /// Get a mutable runtime by name.
    pub fn get_runtime_mut(&mut self, name: &str) -> Option<&mut Box<dyn PluginRuntime>> {
        self.runtimes.get_mut(name)
    }

    /// Initialize all registered runtimes.
    pub fn init_runtimes(&mut self) -> PluginResult<()> {
        for runtime in self.runtimes.values_mut() {
            runtime.init(&self.config)?;
        }
        Ok(())
    }

    /// Discover and load plugins from the plugin directory.
    ///
    /// Plugins that fail to load are logged and left out. Use
    /// [`discover`](Self::discover) to learn which failed and why.
    pub async fn discover_plugins(&mut self) -> PluginResult<Vec<LoadedPlugin>> {
        Ok(self.discover().await?.loaded)
    }

    /// Discover and load the plugins in the plugin directory, reporting each
    /// that could not be loaded.
    ///
    /// A plugin is a directory with a `plugin.toml`, or a single `.lua` file
    /// named for the plugin. Hidden entries, other files and plugins turned off
    /// in the configuration are ignored. Loading does not block the executor:
    /// the runtimes load plugins on blocking threads. The failures are also
    /// kept for [`load_failures`](Self::load_failures).
    pub async fn discover(&mut self) -> PluginResult<Discovery> {
        let mut found = Discovery::default();
        // Respect the global enable switch — when off, the subsystem does nothing.
        if !self.config.enabled {
            tracing::debug!("Plugin system disabled; skipping discovery");
            return Ok(found);
        }

        let plugin_dir = self.config.plugin_dir.clone();
        match std::fs::metadata(&plugin_dir) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
            Err(error) => return Err(error.into()),
        }

        let mut paths = std::fs::read_dir(&plugin_dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        paths.sort();

        for path in paths {
            let hidden = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'));
            let is_plugin_file = path.is_file() && self.runtime_for_file(&path).is_some();
            if hidden || !(path.is_dir() || is_plugin_file) {
                continue;
            }
            // Explicit loading is the single policy and publication path.
            // Discovery differs only in continuing after an individual failure.
            match self.load_prepared_async(&path).await {
                Ok(plugin) => found.loaded.push(plugin),
                Err(Refusal::Disabled(_)) => {
                    tracing::debug!(path = %path.display(), "Skipping disabled plugin");
                }
                Err(Refusal::Failed(error)) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "Skipping plugin that could not be loaded"
                    );
                    found.failed.push(LoadFailure::new(&path, &error));
                }
            }
        }

        self.check_dependencies(&mut found);
        self.failures = found.failed.clone();
        Ok(found)
    }

    /// Unload plugins whose declared dependencies did not load, until every
    /// remaining plugin has its dependencies.
    fn check_dependencies(&mut self, found: &mut Discovery) {
        loop {
            let loaded: Vec<&str> = self.plugins.values().map(|p| p.id.as_str()).collect();
            let Some(unmet) = found.loaded.iter().find_map(|plugin| {
                plugin
                    .metadata
                    .dependencies
                    .iter()
                    .find(|dependency| !loaded.contains(&dependency.as_str()))
                    .map(|dependency| (plugin.handle, dependency.clone()))
            }) else {
                return;
            };
            let (handle, dependency) = unmet;
            let _ = self.unload_plugin(handle);
            if let Some(index) = found.loaded.iter().position(|p| p.handle == handle) {
                let plugin = found.loaded.remove(index);
                found.failed.push(LoadFailure {
                    path: plugin.path,
                    plugin: Some(plugin.id.clone()),
                    error: format!(
                        "plugin '{}' needs plugin '{dependency}', which is not loaded",
                        plugin.id
                    ),
                });
            }
        }
    }

    /// The plugins that could not be loaded in the last [`discover`](Self::discover).
    pub fn load_failures(&self) -> &[LoadFailure] {
        &self.failures
    }

    fn runtime_for_file(&self, path: &Path) -> Option<&str> {
        let extension = format!(".{}", path.extension()?.to_str()?);
        self.runtimes
            .iter()
            .find(|(_, runtime)| runtime.file_extensions().contains(&extension.as_str()))
            .map(|(name, _)| name.as_str())
    }

    /// Everything about loading the plugin at `path` that does not run its code:
    /// its manifest, the policy that applies to it, its runtime and its limits.
    fn prepare(&self, path: &Path) -> Result<Prepared, Refusal> {
        if !self.config.enabled {
            return Err(PluginError::ConfigError {
                message: "Plugin system is disabled".into(),
            }
            .into());
        }
        let (metadata, entry_file) = if path.is_file() {
            // A bare script is a plugin named for its file, with default settings.
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_string();
            let runtime = self
                .runtime_for_file(path)
                .ok_or_else(|| PluginError::ConfigError {
                    message: format!("No plugin runtime handles '{}'", path.display()),
                })?;
            let metadata = PluginMetadata {
                name,
                runtime: runtime.to_string(),
                entry: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                permissions: crate::config::PluginPermissions::unspecified(),
                ..PluginMetadata::default()
            };
            (metadata, path.to_path_buf())
        } else {
            let metadata =
                read_plugin_manifest(&path.join("plugin.toml")).map_err(|error| match error {
                    PluginError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
                        PluginError::ConfigError {
                            message: format!("'{}' has no plugin.toml", path.display()),
                        }
                    }
                    other => other,
                })?;
            let entry_file = path.join(&metadata.entry);
            (metadata, entry_file)
        };

        Self::validate_plugin_name(&metadata.name)?;
        if self.config.is_disabled(&metadata.name) {
            return Err(Refusal::Disabled(metadata.name));
        }
        self.validate_load_policy(&metadata.name)?;
        if let Some(min) = &metadata.min_version
            && !version_at_least(env!("CARGO_PKG_VERSION"), min)?
        {
            return Err(PluginError::ConfigError {
                message: format!(
                    "Plugin '{}' needs gravityfile {min} or newer; this is {}",
                    metadata.name,
                    env!("CARGO_PKG_VERSION")
                ),
            }
            .into());
        }
        if !self.runtimes.contains_key(&metadata.runtime) {
            return Err(PluginError::RuntimeNotAvailable {
                runtime: metadata.runtime.clone(),
            }
            .into());
        }

        // Verify the entry point stays within the plugin directory (path
        // traversal guard). A bare script is its own entry.
        if path.is_dir() {
            let canonical_plugin_dir = dunce::canonicalize(path).map_err(PluginError::Io)?;
            let canonical_entry = dunce::canonicalize(&entry_file).map_err(PluginError::Io)?;
            if !canonical_entry.starts_with(&canonical_plugin_dir) {
                return Err(PluginError::ConfigError {
                    message: format!(
                        "Plugin '{}': entry point '{}' escapes the plugin directory",
                        metadata.name, metadata.entry
                    ),
                }
                .into());
            }
        }

        let sandbox = self.plugin_sandbox(&metadata);
        Ok(Prepared {
            metadata,
            entry_file,
            sandbox,
        })
    }

    /// The limits a plugin runs under: what its manifest asks for, held to what
    /// the host allows. The host's `fs_read_roots` bound every filesystem grant;
    /// a manifest cannot widen them, and `write` and `full` only read, since
    /// plugins have no way to write. Network, environment and command grants
    /// are reserved: no API uses them.
    fn plugin_sandbox(&self, metadata: &PluginMetadata) -> SandboxConfig {
        use crate::config::FilesystemPermission;
        let mut permissions = metadata.permissions.clone();
        if matches!(
            permissions.filesystem,
            FilesystemPermission::Write | FilesystemPermission::Full
        ) {
            permissions.filesystem = FilesystemPermission::Read;
        }
        permissions.network &= self.config.allow_network;
        let mut sandbox = permissions.to_sandbox(
            &self.config.fs_read_roots,
            self.config.default_timeout_ms,
            self.config.max_memory_mb.saturating_mul(1024 * 1024),
        );
        sandbox.max_read_size = SandboxConfig::default().max_read_size;
        sandbox
    }

    /// Record a plugin the runtime has loaded.
    fn publish(
        &mut self,
        prepared: Prepared,
        path: &Path,
        runtime_handle: PluginHandle,
    ) -> LoadedPlugin {
        let runtime = &self.runtimes[&prepared.metadata.runtime];
        let declared = prepared.metadata.hooks.declared();
        let hooks: Vec<String> = HOOK_NAMES
            .iter()
            .filter(|hook| runtime.has_hook(runtime_handle, hook))
            // A manifest that names hooks narrows the plugin to those.
            .filter(|hook| declared.as_ref().is_none_or(|names| names.contains(hook)))
            .map(|name| name.to_string())
            .collect();

        let handle = self.alloc_handle();
        let loaded_plugin = LoadedPlugin {
            handle,
            runtime_handle,
            id: prepared.metadata.name.clone(),
            metadata: prepared.metadata,
            path: path.to_path_buf(),
            hooks,
        };
        self.plugins.insert(handle, loaded_plugin.clone());
        loaded_plugin
    }

    /// Load a single plugin from a path: a plugin directory with a
    /// `plugin.toml`, or a `.lua` file.
    ///
    /// This blocks while the plugin's runtime starts it, which can take
    /// seconds; async code uses [`load_plugin_async`](Self::load_plugin_async).
    pub fn load_plugin(&mut self, path: &Path) -> PluginResult<LoadedPlugin> {
        let prepared = self.prepare(path).map_err(Refusal::into_error)?;
        let runtime = self
            .runtimes
            .get_mut(&prepared.metadata.runtime)
            .expect("runtime checked by prepare");
        let runtime_handle = runtime.load_plugin_sandboxed(
            &prepared.metadata.name,
            &prepared.entry_file,
            &prepared.sandbox,
        )?;
        Ok(self.publish(prepared, path, runtime_handle))
    }

    /// [`load_plugin`](Self::load_plugin) without blocking the calling task.
    pub async fn load_plugin_async(&mut self, path: &Path) -> PluginResult<LoadedPlugin> {
        self.load_prepared_async(path)
            .await
            .map_err(Refusal::into_error)
    }

    async fn load_prepared_async(&mut self, path: &Path) -> Result<LoadedPlugin, Refusal> {
        let prepared = self.prepare(path)?;
        let runtime = self
            .runtimes
            .get_mut(&prepared.metadata.runtime)
            .expect("runtime checked by prepare");
        let runtime_handle = runtime
            .load_plugin_async(
                &prepared.metadata.name,
                &prepared.entry_file,
                Some(&prepared.sandbox),
            )
            .await
            .map_err(Refusal::Failed)?;
        Ok(self.publish(prepared, path, runtime_handle))
    }

    /// Restart a plugin from its source: after its worker was given up on for
    /// repeated failures, or to pick up an edited script. Its state is lost.
    pub fn reload_plugin(&mut self, handle: PluginHandle) -> PluginResult<()> {
        let plugin = self
            .plugins
            .get(&handle)
            .ok_or_else(|| PluginError::ConfigError {
                message: "unknown plugin".into(),
            })?;
        let runtime = self
            .runtimes
            .get_mut(&plugin.metadata.runtime)
            .ok_or_else(|| PluginError::RuntimeNotAvailable {
                runtime: plugin.metadata.runtime.clone(),
            })?;
        runtime.reload_plugin(plugin.runtime_handle)
    }

    /// Unload a plugin.
    pub fn unload_plugin(&mut self, handle: PluginHandle) -> PluginResult<()> {
        let Some(plugin) = self.plugins.get(&handle) else {
            return Ok(());
        };
        let runtime = self
            .runtimes
            .get_mut(&plugin.metadata.runtime)
            .ok_or_else(|| PluginError::RuntimeNotAvailable {
                runtime: plugin.metadata.runtime.clone(),
            })?;
        runtime.unload_plugin(plugin.runtime_handle)?;
        self.plugins.shift_remove(&handle);
        Ok(())
    }

    /// Dispatch a hook to all plugins that implement it, in the order they
    /// were loaded, and return their answers in that order.
    ///
    /// Every plugin that implements the hook is asked, even when one fails: a
    /// plugin that errors, times out or is not running gets a result with
    /// `error` set, so the caller sees it. A hook that can veto an action
    /// ([`Hook::can_veto`]) is asked of every plugin regardless of
    /// `stop_propagation`, and a host that acts on the answer should ask
    /// [`GuardVerdict::of`] rather than look only at `prevent_default`.
    ///
    /// The whole dispatch has a time budget, but running out of it never
    /// discards answers already in: plugins not heard from in time get an
    /// error result, and observers not yet called are skipped.
    pub async fn dispatch_hook(&self, hook: &Hook, ctx: &HookContext) -> Vec<HookResult> {
        use std::time::{Duration, Instant};

        let hook_name = hook.name();
        let targets: Vec<&LoadedPlugin> = self
            .plugins
            .values()
            .filter(|plugin| plugin.hooks.iter().any(|h| h == hook_name))
            .collect();
        let guard = hook.can_veto();

        // A call may wait up to twice the plugin timeout for its turn and then
        // run for one more, plus slack for the process round trip.
        let per_plugin = Duration::from_millis(
            self.config
                .default_timeout_ms
                .max(1)
                .saturating_mul(3)
                .saturating_add(500),
        );
        let budget =
            per_plugin.saturating_mul(u32::try_from(targets.len().max(1)).unwrap_or(u32::MAX));
        let deadline = Instant::now() + budget;

        let mut results = Vec::with_capacity(targets.len());
        for plugin in targets {
            let failed = |reason: String| {
                let mut failed = HookResult::error(reason);
                failed.plugin = Some(plugin.id.clone());
                failed
            };
            let Some(runtime) = self.runtimes.get(&plugin.metadata.runtime) else {
                results.push(failed("its runtime is not available".into()));
                continue;
            };
            if Instant::now() >= deadline {
                tracing::warn!(hook = %hook_name, plugin = %plugin.id, "Hook dispatch ran out of time");
                if guard {
                    results.push(failed("was not asked: the dispatch ran out of time".into()));
                    continue;
                }
                break;
            }
            let call = runtime.call_hook_async(plugin.runtime_handle, hook, ctx);
            let answered = tokio::time::timeout_at(deadline.into(), call).await;
            match answered {
                Ok(Ok(mut result)) => {
                    result.plugin = Some(plugin.id.clone());
                    let stop = result.stop_propagation;
                    results.push(result);
                    // A guard still has every plugin's say: stopping the other
                    // plugins from seeing an event must not stop a veto.
                    if stop && !guard {
                        break;
                    }
                }
                Ok(Err(error)) => {
                    // Report it to the host, and continue with other plugins.
                    tracing::warn!(
                        plugin_id = %plugin.id,
                        error = %error,
                        "Plugin hook dispatch error"
                    );
                    results.push(failed(error.to_string()));
                }
                Err(_) => {
                    tracing::warn!(
                        hook = %hook_name,
                        plugin = %plugin.id,
                        "Hook dispatch exceeded its {budget:?} time budget"
                    );
                    results.push(failed(format!(
                        "did not answer within the {budget:?} dispatch budget"
                    )));
                }
            }
        }
        results
    }

    /// Returns true if any hook result requested that the host's default action
    /// be prevented. Callers that gate a default action on plugins (navigation,
    /// deletion, …) can use this on the [`dispatch_hook`](Self::dispatch_hook)
    /// results.
    pub fn any_prevent_default(results: &[HookResult]) -> bool {
        results.iter().any(|r| r.prevent_default)
    }

    /// Get all loaded plugins.
    pub fn plugins(&self) -> impl Iterator<Item = &LoadedPlugin> {
        self.plugins.values()
    }

    /// Get a loaded plugin by handle.
    pub fn get_plugin(&self, handle: PluginHandle) -> Option<&LoadedPlugin> {
        self.plugins.get(&handle)
    }

    /// Get plugins of a specific kind.
    pub fn plugins_of_kind(&self, kind: PluginKind) -> impl Iterator<Item = &LoadedPlugin> {
        self.plugins
            .values()
            .filter(move |p| p.metadata.kind == kind)
    }

    /// Shutdown all runtimes.
    pub fn shutdown(&mut self) -> PluginResult<()> {
        let mut first_error = None;
        for (name, runtime) in self.runtimes.iter_mut() {
            match runtime.shutdown() {
                Ok(()) => self
                    .plugins
                    .retain(|_, plugin| plugin.metadata.runtime != *name),
                Err(error) => {
                    tracing::warn!(runtime = %name, error = %error, "Plugin runtime shutdown failed");
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new(PluginConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PluginMetadata;
    use crate::hooks::{GuardVerdict, HookResult};
    use std::time::Duration;

    #[tokio::test]
    async fn discovery_order_defines_stable_identity_selection_and_hook_order() {
        let root = tempfile::tempdir().unwrap();
        // Deliberately create in a different order than the documented path order.
        for (directory, name, value) in [
            ("zeta", "second", 2),
            ("mirror", "first", 99),
            ("alpha", "first", 1),
        ] {
            let path = root.path().join(directory);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("plugin.toml"), format!("name = '{name}'\n")).unwrap();
            std::fs::write(path.join("main.lua"), format!("return {{ on_startup = function(self, hook) return {{ handled = true, value = {value} }} end }}")).unwrap();
        }
        let mut manager =
            PluginManager::new(PluginConfig::default().with_plugin_dir(root.path().to_path_buf()));
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        let loaded = manager.discover_plugins().await.unwrap();
        assert_eq!(
            loaded
                .iter()
                .map(|plugin| plugin.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(loaded[0].path, root.path().join("alpha"));
        let results = manager
            .dispatch_hook(&Hook::OnStartup, &HookContext::new())
            .await;
        assert_eq!(
            results
                .iter()
                .map(|result| result.value.as_ref().and_then(Value::as_i64))
                .collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
    }

    #[tokio::test]
    async fn oversized_manifest_is_rejected_without_blocking_healthy_discovery() {
        let root = tempfile::tempdir().unwrap();
        let bad = root.path().join("oversized");
        let good = root.path().join("healthy");
        std::fs::create_dir(&bad).unwrap();
        std::fs::create_dir(&good).unwrap();
        std::fs::File::create(bad.join("plugin.toml"))
            .unwrap()
            .set_len(64 * 1024 + 1)
            .unwrap();
        std::fs::write(good.join("plugin.toml"), "name = 'healthy'\n").unwrap();
        std::fs::write(good.join("main.lua"), "return {}").unwrap();
        let mut manager =
            PluginManager::new(PluginConfig::default().with_plugin_dir(root.path().to_path_buf()));
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        assert!(manager.load_plugin(&bad).is_err());
        let loaded = manager.discover_plugins().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "healthy");
    }

    #[tokio::test]
    async fn explicit_loading_obeys_disable_policy_before_runtime_execution() {
        let root = tempfile::tempdir().unwrap();
        let mut manager = PluginManager::new(PluginConfig {
            enabled: false,
            ..Default::default()
        });
        assert!(matches!(
            manager.load_plugin(&root.path().join("absent")),
            Err(PluginError::ConfigError { .. })
        ));
        assert!(manager.discover_plugins().await.unwrap().is_empty());
        std::fs::write(root.path().join("plugin.toml"), "name = 'blocked'\n").unwrap();
        let mut manager = PluginManager::new(PluginConfig::default().disable_plugin("blocked"));
        // No runtime or entry file: policy must reject before either is consulted.
        let error = manager.load_plugin(root.path()).unwrap_err();
        assert!(
            matches!(error, PluginError::ConfigError { message } if message.contains("disabled"))
        );
    }

    #[tokio::test]
    async fn rediscovery_and_explicit_load_do_not_duplicate_plugin_identity() {
        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("one");
        std::fs::create_dir(&plugin).unwrap();
        std::fs::write(plugin.join("plugin.toml"), "name = 'one'\n").unwrap();
        std::fs::write(plugin.join("main.lua"), "return {}").unwrap();
        let mut manager =
            PluginManager::new(PluginConfig::default().with_plugin_dir(root.path().to_path_buf()));
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        let first = manager.discover_plugins().await.unwrap();
        assert_eq!(first.len(), 1);
        assert!(manager.discover_plugins().await.unwrap().is_empty());
        assert!(manager.load_plugin(&plugin).is_err());
        assert_eq!(manager.plugins.len(), 1);
        manager.unload_plugin(first[0].handle).unwrap();
        assert!(manager.load_plugin(&plugin).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn manifest_reader_rejects_symlinks_and_fifos() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("actual.toml");
        std::fs::write(&target, "name = 'healthy'\n").unwrap();
        let link = root.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_plugin_manifest(&link).is_err());
        let fifo = root.path().join("pipe.toml");
        let native = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the NUL-terminated path is valid for this call, in our private fixture.
        assert_eq!(unsafe { libc::mkfifo(native.as_ptr(), 0o600) }, 0);
        assert!(read_plugin_manifest(&fifo).is_err());
    }

    #[test]
    fn source_loading_rejects_oversize_and_nonregular_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("large.lua");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(1024 * 1024 + 1)
            .unwrap();
        assert!(read_plugin_source(&path).is_err());
        assert!(read_plugin_source(root.path()).is_err());
        std::fs::write(&path, "return {}").unwrap();
        assert_eq!(read_plugin_source(&path).unwrap(), "return {}");
        #[cfg(unix)]
        {
            let link = root.path().join("link.lua");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_plugin_source(&link).is_err());
        }
    }

    /// A minimal runtime whose async hook sleeps for a configurable delay,
    /// letting us exercise the Tower dispatch timeout budget deterministically.
    #[derive(Default)]
    struct SleepRuntime {
        delay: Duration,
        runtime_name: Option<&'static str>,
        fail_cleanup: std::sync::Arc<std::sync::atomic::AtomicBool>,
        shutdown_calls: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl PluginRuntime for SleepRuntime {
        fn name(&self) -> &'static str {
            self.runtime_name.unwrap_or("mock")
        }
        fn file_extensions(&self) -> &'static [&'static str] {
            &[".mock"]
        }
        fn init(&mut self, _config: &PluginConfig) -> PluginResult<()> {
            Ok(())
        }
        fn load_plugin(&mut self, _id: &str, _source: &Path) -> PluginResult<PluginHandle> {
            Ok(PluginHandle(0))
        }
        fn unload_plugin(&mut self, _handle: PluginHandle) -> PluginResult<()> {
            if self.fail_cleanup.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(PluginError::ConfigError {
                    message: "injected cleanup failure".into(),
                });
            }
            Ok(())
        }
        fn get_metadata(&self, _handle: PluginHandle) -> Option<&PluginMetadata> {
            None
        }
        fn has_hook(&self, _handle: PluginHandle, _hook_name: &str) -> bool {
            true
        }
        fn call_hook_sync(
            &self,
            _handle: PluginHandle,
            _hook: &Hook,
            _ctx: &HookContext,
        ) -> PluginResult<HookResult> {
            Ok(HookResult {
                handled: true,
                ..Default::default()
            })
        }
        fn call_hook_async<'a>(
            &'a self,
            _handle: PluginHandle,
            _hook: &'a Hook,
            _ctx: &'a HookContext,
        ) -> BoxFuture<'a, PluginResult<HookResult>> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(HookResult {
                    handled: true,
                    ..Default::default()
                })
            })
        }
        fn call_method<'a>(
            &'a self,
            _handle: PluginHandle,
            _method: &'a str,
            _args: Vec<Value>,
        ) -> BoxFuture<'a, PluginResult<Value>> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn create_isolated_context(
            &self,
            _sandbox: &SandboxConfig,
        ) -> PluginResult<Box<dyn IsolatedContext>> {
            Err(PluginError::RuntimeNotAvailable {
                runtime: "mock".into(),
            })
        }
        fn loaded_plugins(&self) -> Vec<PluginHandle> {
            vec![PluginHandle(0)]
        }
        fn shutdown(&mut self) -> PluginResult<()> {
            self.shutdown_calls.lock().unwrap().push(self.name());
            self.unload_plugin(PluginHandle(0))
        }
    }

    fn mock_metadata() -> PluginMetadata {
        PluginMetadata {
            name: "mock".into(),
            version: "0.0.0".into(),
            description: String::new(),
            author: String::new(),
            url: String::new(),
            runtime: "mock".into(),
            kind: PluginKind::default(),
            entry: "main.mock".into(),
            min_version: None,
            hooks: Default::default(),
            permissions: Default::default(),
            dependencies: vec![],
        }
    }

    /// Build a manager wired with a single mock plugin subscribed to `on_startup`,
    /// whose async hook sleeps for `delay`.
    fn manager_with_sleeping_plugin(timeout_ms: u64, delay: Duration) -> PluginManager {
        let config = PluginConfig {
            default_timeout_ms: timeout_ms,
            ..Default::default()
        };
        let mut pm = PluginManager::new(config);
        pm.register_runtime(Box::new(SleepRuntime {
            delay,
            ..Default::default()
        }))
        .unwrap();
        let handle = pm.alloc_handle();
        pm.plugins.insert(
            handle,
            LoadedPlugin {
                handle,
                runtime_handle: PluginHandle(0),
                id: "mock".into(),
                metadata: mock_metadata(),
                path: std::path::PathBuf::from("/tmp/mock"),
                hooks: vec!["on_startup".into()],
            },
        );
        pm
    }

    #[test]
    fn runtime_registration_cannot_replace_loaded_handle_ownership() {
        let mut pm = manager_with_sleeping_plugin(100, Duration::ZERO);
        assert!(pm.register_runtime(Box::<SleepRuntime>::default()).is_err());
        assert_eq!(pm.plugins.len(), 1);
        assert_eq!(pm.runtimes.len(), 1);
        pm.unload_plugin(PluginHandle(0)).unwrap();
        assert!(pm.plugins.is_empty());
    }

    #[test]
    fn failed_unload_preserves_handle_for_retry() {
        let mut pm = manager_with_sleeping_plugin(100, Duration::ZERO);
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        pm.runtimes.clear();
        pm.register_runtime(Box::new(SleepRuntime {
            fail_cleanup: fail.clone(),
            ..Default::default()
        }))
        .unwrap();
        assert!(pm.unload_plugin(PluginHandle(0)).is_err());
        assert!(pm.plugins.contains_key(&PluginHandle(0)));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        pm.unload_plugin(PluginHandle(0)).unwrap();
        assert!(pm.plugins.is_empty());
    }

    #[test]
    fn shutdown_attempts_every_runtime_and_retains_only_failed_ownership() {
        let mut pm = manager_with_sleeping_plugin(100, Duration::ZERO);
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        pm.runtimes.clear();
        pm.register_runtime(Box::new(SleepRuntime {
            fail_cleanup: fail.clone(),
            shutdown_calls: calls.clone(),
            ..Default::default()
        }))
        .unwrap();
        pm.register_runtime(Box::new(SleepRuntime {
            runtime_name: Some("healthy"),
            shutdown_calls: calls.clone(),
            ..Default::default()
        }))
        .unwrap();
        let mut healthy = pm.plugins[&PluginHandle(0)].clone();
        healthy.handle = pm.alloc_handle();
        healthy.metadata.runtime = "healthy".into();
        pm.plugins.insert(healthy.handle, healthy);
        assert!(pm.shutdown().is_err());
        assert_eq!(*calls.lock().unwrap(), ["mock", "healthy"]);
        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins.contains_key(&PluginHandle(0)));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        pm.shutdown().unwrap();
        assert!(pm.plugins.is_empty());
    }

    #[tokio::test]
    async fn dispatch_returns_result_within_budget() {
        // Hook completes well inside the budget → its result is returned.
        let pm = manager_with_sleeping_plugin(50, Duration::from_millis(0));
        let ctx = HookContext::new();
        let results = pm.dispatch_hook(&Hook::OnStartup, &ctx).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].handled);
    }

    #[test]
    fn any_prevent_default_reflects_veto() {
        let allow = HookResult {
            handled: true,
            ..Default::default()
        };
        let veto = HookResult {
            handled: true,
            prevent_default: true,
            ..Default::default()
        };
        assert!(!PluginManager::any_prevent_default(&[]));
        assert!(!PluginManager::any_prevent_default(std::slice::from_ref(
            &allow
        )));
        assert!(PluginManager::any_prevent_default(&[allow, veto]));
    }

    #[tokio::test]
    async fn dispatch_reports_a_plugin_that_overruns_the_budget_instead_of_dropping_everything() {
        // Budget is three times the plugin timeout plus 500ms; a 2s hook blows it.
        // The answer is an error result for that plugin, so a caller that gates an
        // action on it can fail closed, not an empty list that reads as "no objection".
        let pm = manager_with_sleeping_plugin(10, Duration::from_secs(2));
        let ctx = HookContext::new();
        let results = pm.dispatch_hook(&Hook::OnStartup, &ctx).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].plugin.as_deref(), Some("mock"));
        assert!(results[0].error.as_deref().unwrap().contains("budget"));
    }

    /// What a scripted plugin does when asked.
    #[derive(Clone)]
    enum Script {
        Allow,
        Veto,
        StopPropagation,
        Fail(&'static str),
        Sleep(Duration),
    }

    /// A runtime whose plugins are numbered handles with a scripted answer each.
    struct ScriptedRuntime(Vec<Script>);

    impl PluginRuntime for ScriptedRuntime {
        fn name(&self) -> &'static str {
            "mock"
        }
        fn file_extensions(&self) -> &'static [&'static str] {
            &[".mock"]
        }
        fn init(&mut self, _config: &PluginConfig) -> PluginResult<()> {
            Ok(())
        }
        fn load_plugin(&mut self, _id: &str, _source: &Path) -> PluginResult<PluginHandle> {
            Ok(PluginHandle(0))
        }
        fn unload_plugin(&mut self, _handle: PluginHandle) -> PluginResult<()> {
            Ok(())
        }
        fn get_metadata(&self, _handle: PluginHandle) -> Option<&PluginMetadata> {
            None
        }
        fn has_hook(&self, _handle: PluginHandle, _hook_name: &str) -> bool {
            true
        }
        fn call_hook_sync(
            &self,
            _handle: PluginHandle,
            _hook: &Hook,
            _ctx: &HookContext,
        ) -> PluginResult<HookResult> {
            unreachable!("dispatch is async")
        }
        fn call_hook_async<'a>(
            &'a self,
            handle: PluginHandle,
            _hook: &'a Hook,
            _ctx: &'a HookContext,
        ) -> BoxFuture<'a, PluginResult<HookResult>> {
            let script = self.0[handle.id()].clone();
            Box::pin(async move {
                match script {
                    Script::Allow => Ok(HookResult::ok()),
                    Script::Veto => Ok(HookResult::ok().prevent_default()),
                    Script::StopPropagation => Ok(HookResult::ok().stop_propagation()),
                    Script::Fail(message) => Err(PluginError::ExecutionError {
                        name: "scripted".into(),
                        message: message.into(),
                    }),
                    Script::Sleep(delay) => {
                        tokio::time::sleep(delay).await;
                        Ok(HookResult::ok())
                    }
                }
            })
        }
        fn call_method<'a>(
            &'a self,
            _handle: PluginHandle,
            _method: &'a str,
            _args: Vec<Value>,
        ) -> BoxFuture<'a, PluginResult<Value>> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn create_isolated_context(
            &self,
            _sandbox: &SandboxConfig,
        ) -> PluginResult<Box<dyn IsolatedContext>> {
            Err(PluginError::RuntimeNotAvailable {
                runtime: "mock".into(),
            })
        }
        fn loaded_plugins(&self) -> Vec<PluginHandle> {
            (0..self.0.len()).map(PluginHandle).collect()
        }
        fn shutdown(&mut self) -> PluginResult<()> {
            Ok(())
        }
    }

    /// A manager with one plugin per script, named `p0`, `p1`, ...
    fn scripted(timeout_ms: u64, scripts: Vec<Script>) -> PluginManager {
        let mut pm = PluginManager::new(PluginConfig {
            default_timeout_ms: timeout_ms,
            ..Default::default()
        });
        let count = scripts.len();
        pm.register_runtime(Box::new(ScriptedRuntime(scripts)))
            .unwrap();
        for index in 0..count {
            let handle = pm.alloc_handle();
            pm.plugins.insert(
                handle,
                LoadedPlugin {
                    handle,
                    runtime_handle: PluginHandle(index),
                    id: format!("p{index}"),
                    metadata: mock_metadata(),
                    path: std::path::PathBuf::from("/tmp/mock"),
                    hooks: vec!["on_delete_start".into(), "on_startup".into()],
                },
            );
        }
        pm
    }

    fn delete_hook() -> Hook {
        Hook::OnDeleteStart {
            items: vec!["/tmp/x".into()],
            use_trash: true,
        }
    }

    #[tokio::test]
    async fn a_veto_survives_a_later_plugin_overrunning_the_budget() {
        let pm = scripted(
            10,
            vec![Script::Veto, Script::Sleep(Duration::from_secs(3))],
        );
        let results = pm.dispatch_hook(&delete_hook(), &HookContext::new()).await;
        assert_eq!(results.len(), 2, "{results:?}");
        assert!(results[0].prevent_default);
        assert!(results[1].error.is_some());
        assert_eq!(
            GuardVerdict::of(&results),
            GuardVerdict::Vetoed {
                plugin: Some("p0".into())
            }
        );
    }

    #[tokio::test]
    async fn stop_propagation_does_not_skip_a_guard_but_does_skip_observers() {
        let pm = scripted(100, vec![Script::StopPropagation, Script::Veto]);
        let guard = pm.dispatch_hook(&delete_hook(), &HookContext::new()).await;
        assert_eq!(guard.len(), 2);
        assert!(GuardVerdict::of(&guard).is_blocked());
        let observers = pm
            .dispatch_hook(&Hook::OnStartup, &HookContext::new())
            .await;
        assert_eq!(
            observers.len(),
            1,
            "observers still stop at stop_propagation"
        );
    }

    #[tokio::test]
    async fn a_guard_that_fails_blocks_the_action_with_its_reason() {
        let pm = scripted(
            100,
            vec![Script::Allow, Script::Fail("attempt to index nil")],
        );
        let results = pm.dispatch_hook(&delete_hook(), &HookContext::new()).await;
        let verdict = GuardVerdict::of(&results);
        assert!(verdict.is_blocked());
        assert!(
            matches!(&verdict, GuardVerdict::Failed { plugin, reason }
                if plugin.as_deref() == Some("p1") && reason.contains("attempt to index nil")),
            "{verdict:?}"
        );
        assert!(verdict.explanation().unwrap().contains("p1"));
        let allowed = scripted(100, vec![Script::Allow, Script::Allow]);
        let results = allowed
            .dispatch_hook(&delete_hook(), &HookContext::new())
            .await;
        assert_eq!(GuardVerdict::of(&results), GuardVerdict::Allowed);
        assert_eq!(GuardVerdict::of(&[]), GuardVerdict::Allowed);
    }

    #[test]
    fn only_deletion_can_be_vetoed() {
        assert!(delete_hook().can_veto());
        assert!(!Hook::OnStartup.can_veto());
    }

    fn lua_manager(root: &Path) -> PluginManager {
        let mut manager = PluginManager::new(
            PluginConfig::default()
                .with_plugin_dir(root.to_path_buf())
                .with_fs_read_roots(vec![root.to_path_buf()]),
        );
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        manager
    }

    #[tokio::test]
    async fn bare_lua_files_are_plugins_named_for_the_file() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("hello.lua"),
            "return { on_startup = function() return { value = 1 } end }",
        )
        .unwrap();
        std::fs::write(root.path().join(".hidden.lua"), "this is not lua").unwrap();
        std::fs::write(root.path().join("README.md"), "docs").unwrap();
        let mut manager = lua_manager(root.path());
        let found = manager.discover().await.unwrap();
        assert!(found.failed.is_empty(), "{:?}", found.failed);
        assert_eq!(found.loaded.len(), 1);
        assert_eq!(found.loaded[0].id, "hello");
        assert_eq!(found.loaded[0].path, root.path().join("hello.lua"));
        assert_eq!(found.loaded[0].hooks, ["on_startup"]);
        let results = manager
            .dispatch_hook(&Hook::OnStartup, &HookContext::new())
            .await;
        assert_eq!(results[0].value.as_ref().and_then(Value::as_i64), Some(1));
    }

    #[tokio::test]
    async fn discovery_reports_each_plugin_that_cannot_load() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("broken.lua"), "return {").unwrap();
        std::fs::write(root.path().join("bad name.lua"), "return {}").unwrap();
        std::fs::write(root.path().join("good.lua"), "return {}").unwrap();
        std::fs::create_dir(root.path().join("no_manifest")).unwrap();
        std::fs::write(root.path().join("no_manifest/main.lua"), "return {}").unwrap();
        let newer = root.path().join("newer");
        std::fs::create_dir(&newer).unwrap();
        std::fs::write(
            newer.join("plugin.toml"),
            "name = 'newer'\nmin_version = '99.0'\n",
        )
        .unwrap();
        std::fs::write(newer.join("main.lua"), "return {}").unwrap();
        let mut manager = lua_manager(root.path());
        let found = manager.discover().await.unwrap();
        assert_eq!(
            found
                .loaded
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["good"]
        );
        let failed: Vec<String> = found.failed.iter().map(LoadFailure::summary).collect();
        assert_eq!(failed.len(), 4, "{failed:#?}");
        assert!(failed.iter().any(|f| f.starts_with("broken.lua: ")));
        assert!(failed.iter().any(|f| f.contains("no plugin.toml")));
        assert!(failed.iter().any(|f| f.contains("needs gravityfile 99.0")));
        assert!(failed.iter().any(|f| f.contains("bad name")));
        assert_eq!(manager.load_failures(), found.failed.as_slice());
    }

    #[tokio::test]
    async fn disabled_plugins_are_skipped_without_a_failure() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("quiet.lua"), "return {}").unwrap();
        let mut manager = PluginManager::new(
            PluginConfig::default()
                .with_plugin_dir(root.path().to_path_buf())
                .disable_plugin("quiet"),
        );
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        let found = manager.discover().await.unwrap();
        assert!(found.loaded.is_empty() && found.failed.is_empty());
    }

    #[tokio::test]
    async fn a_plugin_whose_dependency_is_missing_is_unloaded_and_reported() {
        let root = tempfile::tempdir().unwrap();
        for (name, extra) in [("base", ""), ("needy", "dependencies = ['absent']\n")] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("plugin.toml"), format!("name = '{name}'\n{extra}")).unwrap();
            std::fs::write(dir.join("main.lua"), "return {}").unwrap();
        }
        let mut manager = lua_manager(root.path());
        let found = manager.discover().await.unwrap();
        assert_eq!(found.loaded.len(), 1);
        assert_eq!(found.loaded[0].id, "base");
        assert!(found.failed[0].error.contains("needs plugin 'absent'"));
        assert_eq!(manager.plugins().count(), 1);
    }

    #[tokio::test]
    async fn a_manifest_that_names_hooks_narrows_the_plugin_to_them() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("narrow");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            "name = 'narrow'\n[hooks]\non_startup = true\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("main.lua"),
            "return { on_startup = function() end, on_shutdown = function() end }",
        )
        .unwrap();
        let mut manager = lua_manager(root.path());
        let found = manager.discover().await.unwrap();
        assert_eq!(found.loaded[0].hooks, ["on_startup"]);
    }

    #[tokio::test]
    async fn manifest_permissions_decide_whether_a_plugin_gets_fs() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data.txt");
        std::fs::write(&data, "hello").unwrap();
        let code = format!(
            "return {{ on_startup = function() return {{ value = type(fs) == 'table' and fs.read({:?}) or 'no fs' }} end }}",
            data.display().to_string()
        );
        for (name, permissions) in [
            ("default", ""),
            ("reader", "[permissions]\nfilesystem = 'read'\n"),
            ("denied", "[permissions]\nfilesystem = 'none'\n"),
            // Asking for more than reading changes nothing: there is no write API.
            ("full", "[permissions]\nfilesystem = 'full'\n"),
        ] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("plugin.toml"),
                format!("name = '{name}'\n{permissions}"),
            )
            .unwrap();
            std::fs::write(dir.join("main.lua"), &code).unwrap();
        }
        let mut manager = lua_manager(root.path());
        let found = manager.discover().await.unwrap();
        assert!(found.failed.is_empty(), "{:?}", found.failed);
        let results = manager
            .dispatch_hook(&Hook::OnStartup, &HookContext::new())
            .await;
        assert_eq!(results.len(), 4);
        for result in results {
            let expected = match result.plugin.as_deref().unwrap() {
                "denied" => "no fs",
                _ => "hello",
            };
            assert_eq!(
                result.value.as_ref().and_then(Value::as_str),
                Some(expected),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn full_filesystem_permission_does_not_reach_outside_the_scan_root() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "secret").unwrap();
        let dir = root.path().join("greedy");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            "name = 'greedy'\n[permissions]\nfilesystem = 'full'\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("main.lua"),
            format!(
                "return {{ on_startup = function() local ok = pcall(fs.read, {:?}); return {{ value = ok }} end }}",
                secret.display().to_string()
            ),
        )
        .unwrap();
        let scan_root = root.path().join("scan");
        std::fs::create_dir(&scan_root).unwrap();
        let mut manager = PluginManager::new(
            PluginConfig::default()
                .with_plugin_dir(root.path().to_path_buf())
                .with_fs_read_roots(vec![scan_root]),
        );
        manager
            .register_runtime(Box::new(crate::lua::LuaRuntime::new().unwrap()))
            .unwrap();
        manager.init_runtimes().unwrap();
        manager.discover().await.unwrap();
        let results = manager
            .dispatch_hook(&Hook::OnStartup, &HookContext::new())
            .await;
        assert_eq!(results[0].value, Some(Value::Bool(false)), "{results:?}");
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(version_at_least("0.4.2", "0.4").unwrap());
        assert!(version_at_least("0.4.2", "0.4.2").unwrap());
        assert!(version_at_least("0.10.0", "0.9.9").unwrap());
        assert!(version_at_least("1.0.0-dev", "1").unwrap());
        assert!(!version_at_least("0.4.2", "0.5").unwrap());
        assert!(version_at_least("0.4.2", "soon").is_err());
    }

    #[test]
    fn settings_apply_to_the_plugin_configuration() {
        let settings: crate::PluginSettings =
            toml::from_str("enabled = false\ndisabled = ['noisy']\ntimeout_ms = 2500\n").unwrap();
        let config = PluginConfig::default().with_settings(&settings);
        assert!(!config.enabled && config.is_disabled("noisy"));
        assert_eq!(config.default_timeout_ms, 2500);
        assert_eq!(
            PluginConfig::default()
                .with_settings(&Default::default())
                .default_timeout_ms,
            PluginConfig::default().default_timeout_ms
        );
        assert!(toml::from_str::<crate::PluginSettings>("enabeld = true").is_err());
    }
}
