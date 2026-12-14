//! Plugin configuration and metadata.

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::types::PluginKind;

/// Global plugin system configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginConfig {
    /// Directory where plugins are stored.
    #[serde(with = "crate::pathwire")]
    pub plugin_dir: PathBuf,

    /// Directory for plugin configuration files.
    #[serde(with = "crate::pathwire")]
    pub config_dir: PathBuf,

    /// Whether to enable the plugin system.
    pub enabled: bool,

    /// Default timeout for plugin operations in milliseconds.
    pub default_timeout_ms: u64,

    /// Maximum memory per plugin in MB (0 = unlimited).
    pub max_memory_mb: usize,

    /// Whether to allow plugins to access the network.
    pub allow_network: bool,

    /// List of disabled plugin names.
    pub disabled_plugins: HashSet<String>,

    /// Directories the plugin filesystem API may read from (e.g. the scan root).
    /// Empty means the filesystem API denies all reads (the safe default).
    #[serde(with = "crate::pathwire::vec")]
    pub fs_read_roots: Vec<PathBuf>,
}

impl Default for PluginConfig {
    fn default() -> Self {
        let dirs = gravityfile_core::paths::Dirs::discover()
            .unwrap_or_else(|| gravityfile_core::paths::Dirs::under(std::path::Path::new(".")));

        Self {
            plugin_dir: dirs.plugin_dir(),
            config_dir: dirs.config,
            enabled: true,
            default_timeout_ms: 5000,
            max_memory_mb: 256,
            allow_network: false,
            disabled_plugins: HashSet::new(),
            fs_read_roots: Vec::new(),
        }
    }
}

impl PluginConfig {
    /// Create a new config with a custom plugin directory.
    pub fn with_plugin_dir(mut self, dir: PathBuf) -> Self {
        self.plugin_dir = dir;
        self
    }

    /// Set the default timeout.
    pub fn with_timeout(mut self, timeout_ms: u64) -> Self {
        self.default_timeout_ms = timeout_ms;
        self
    }

    /// Disable a specific plugin.
    pub fn disable_plugin(mut self, name: impl Into<String>) -> Self {
        self.disabled_plugins.insert(name.into());
        self
    }

    /// Check if a plugin is disabled.
    pub fn is_disabled(&self, name: &str) -> bool {
        self.disabled_plugins.contains(name)
    }

    /// Set the directories the plugin filesystem API may read from.
    pub fn with_fs_read_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.fs_read_roots = roots;
        self
    }
}

/// The part of the plugin configuration a person sets, in a settings file:
///
/// ```toml
/// [plugins]
/// enabled = true
/// disabled = ["noisy"]
/// timeout_ms = 2000
/// ```
///
/// Everything is optional; what is left out keeps its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginSettings {
    /// Turn the whole plugin system off with `false`.
    pub enabled: Option<bool>,
    /// Plugins, by name, that are not loaded.
    pub disabled: Vec<String>,
    /// How long, in milliseconds, one plugin call may take.
    pub timeout_ms: Option<u64>,
    /// How much memory, in megabytes, one plugin may use; 0 is unlimited.
    pub max_memory_mb: Option<usize>,
}

impl PluginConfig {
    /// Apply what a person set in their settings.
    pub fn with_settings(mut self, settings: &PluginSettings) -> Self {
        if let Some(enabled) = settings.enabled {
            self.enabled = enabled;
        }
        self.disabled_plugins
            .extend(settings.disabled.iter().cloned());
        if let Some(timeout_ms) = settings.timeout_ms.filter(|ms| *ms > 0) {
            self.default_timeout_ms = timeout_ms;
        }
        if let Some(max_memory_mb) = settings.max_memory_mb {
            self.max_memory_mb = max_memory_mb;
        }
        self
    }
}

/// Metadata about a plugin from its plugin.toml file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginMetadata {
    /// Plugin name (unique identifier).
    pub name: String,

    /// Plugin version.
    #[serde(default = "default_version")]
    pub version: String,

    /// Human-readable description.
    #[serde(default)]
    pub description: String,

    /// Plugin author.
    #[serde(default)]
    pub author: String,

    /// Plugin homepage/repository URL.
    #[serde(default)]
    pub url: String,

    /// Runtime to use (`lua`).
    #[serde(default = "default_runtime")]
    pub runtime: String,

    /// Plugin kind/category.
    #[serde(default)]
    pub kind: PluginKind,

    /// Entry point file (relative to plugin directory).
    #[serde(default = "default_entry")]
    pub entry: String,

    /// Minimum gravityfile version required.
    #[serde(default)]
    pub min_version: Option<String>,

    /// Hooks this plugin wants to receive.
    #[serde(default)]
    pub hooks: PluginHooks,

    /// Permissions requested by this plugin. A manifest with no
    /// `[permissions]` table asks to read the scanned directory.
    #[serde(default = "PluginPermissions::unspecified")]
    pub permissions: PluginPermissions,

    /// Plugin dependencies (other plugin names).
    #[serde(default)]
    pub dependencies: Vec<String>,
}

fn default_version() -> String {
    "0.1.0".to_string()
}

fn default_runtime() -> String {
    "lua".to_string()
}

fn default_entry() -> String {
    "main.lua".to_string()
}

impl Default for PluginMetadata {
    fn default() -> Self {
        Self {
            name: String::new(),
            version: default_version(),
            description: String::new(),
            author: String::new(),
            url: String::new(),
            runtime: default_runtime(),
            kind: PluginKind::Hook,
            entry: default_entry(),
            min_version: None,
            hooks: PluginHooks::default(),
            permissions: PluginPermissions::default(),
            dependencies: vec![],
        }
    }
}

/// Hooks that a plugin wants to receive. When a manifest names none, the
/// plugin receives every hook it defines.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginHooks {
    /// Navigation events.
    #[serde(default)]
    pub on_navigate: bool,
    #[serde(default)]
    pub on_drill_down: bool,
    #[serde(default)]
    pub on_back: bool,

    /// Scan events.
    #[serde(default)]
    pub on_scan_start: bool,
    #[serde(default)]
    pub on_scan_progress: bool,
    #[serde(default)]
    pub on_scan_complete: bool,

    /// File operation events.
    #[serde(default)]
    pub on_delete_start: bool,
    #[serde(default)]
    pub on_delete_complete: bool,
    #[serde(default)]
    pub on_copy_start: bool,
    #[serde(default)]
    pub on_copy_complete: bool,
    #[serde(default)]
    pub on_move_start: bool,
    #[serde(default)]
    pub on_move_complete: bool,

    /// UI events.
    #[serde(default)]
    pub on_render: bool,
    #[serde(default)]
    pub on_action: bool,
    #[serde(default)]
    pub on_mode_change: bool,

    /// Lifecycle events.
    #[serde(default)]
    pub on_startup: bool,
    #[serde(default)]
    pub on_shutdown: bool,
}

impl PluginHooks {
    /// The hooks the manifest names that the host dispatches, or `None` when
    /// it names no hook at all, which means "every hook the plugin defines".
    /// The manifest can name hooks the host does not dispatch; they are ignored.
    pub fn declared(&self) -> Option<Vec<&'static str>> {
        let named = [
            ("on_navigate", self.on_navigate),
            ("on_scan_start", self.on_scan_start),
            ("on_scan_complete", self.on_scan_complete),
            ("on_delete_start", self.on_delete_start),
            ("on_delete_complete", self.on_delete_complete),
            ("on_copy_complete", self.on_copy_complete),
            ("on_move_complete", self.on_move_complete),
            ("on_startup", self.on_startup),
            ("on_shutdown", self.on_shutdown),
        ];
        let unsupported = self.on_drill_down
            || self.on_back
            || self.on_scan_progress
            || self.on_copy_start
            || self.on_move_start
            || self.on_render
            || self.on_action
            || self.on_mode_change;
        let known: Vec<&'static str> = named
            .into_iter()
            .filter_map(|(name, on)| on.then_some(name))
            .collect();
        (unsupported || !known.is_empty()).then_some(known)
    }
}

/// Permissions requested by a plugin.
///
/// The manifest asks; the host decides. Filesystem access is held to the
/// scanned directory, whatever the manifest says. `network`, `commands` and
/// `env` are reserved: plugins have no API that uses them, so nothing is
/// granted.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginPermissions {
    /// Filesystem access level. Left out of a manifest, it is `read`, which
    /// is what plugins have always had; say `none` to deny it.
    #[serde(default = "FilesystemPermission::unspecified")]
    pub filesystem: FilesystemPermission,

    /// Network access.
    #[serde(default)]
    pub network: bool,

    /// Allowed external commands.
    #[serde(default)]
    pub commands: Vec<String>,

    /// Environment variable access.
    #[serde(default)]
    pub env: bool,
}

/// Filesystem permission levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilesystemPermission {
    /// No filesystem access.
    #[default]
    None,

    /// Read-only access to scan root.
    Read,

    /// Read/write access to scan root.
    Write,

    /// Full filesystem access (dangerous).
    Full,
}

impl FilesystemPermission {
    /// What a manifest that does not say gets.
    fn unspecified() -> Self {
        Self::Read
    }
}

impl PluginPermissions {
    /// What a manifest that asks for nothing in particular gets: to read the
    /// scanned directory, and nothing else.
    pub(crate) fn unspecified() -> Self {
        Self {
            filesystem: FilesystemPermission::unspecified(),
            ..Self::default()
        }
    }

    /// Check if plugin can read files.
    pub fn can_read(&self) -> bool {
        !matches!(self.filesystem, FilesystemPermission::None)
    }

    /// Check if plugin can write files.
    pub fn can_write(&self) -> bool {
        matches!(
            self.filesystem,
            FilesystemPermission::Write | FilesystemPermission::Full
        )
    }

    /// Check if plugin can run a command.
    pub fn can_run_command(&self, cmd: &str) -> bool {
        self.commands.iter().any(|c| c == cmd || c == "*")
    }

    /// Build a [`SandboxConfig`](crate::sandbox::SandboxConfig) enforcing these
    /// declared permissions, scoped to `roots` (e.g. the scan root). This is the
    /// bridge that turns the per-plugin permission declaration into an actually
    /// enforced sandbox for isolated execution.
    pub fn to_sandbox(
        &self,
        roots: &[PathBuf],
        timeout_ms: u64,
        max_memory: usize,
    ) -> crate::sandbox::SandboxConfig {
        use crate::sandbox::{Permission, SandboxConfig};

        let mut sandbox = SandboxConfig::minimal();
        sandbox.timeout_ms = timeout_ms;
        sandbox.max_memory = max_memory;

        match self.filesystem {
            FilesystemPermission::None => {}
            FilesystemPermission::Read => {
                sandbox.permissions.insert(Permission::Read);
                sandbox.allowed_read_paths = roots.to_vec();
            }
            FilesystemPermission::Write => {
                sandbox.permissions.insert(Permission::Read);
                sandbox.permissions.insert(Permission::Write);
                sandbox.allowed_read_paths = roots.to_vec();
                sandbox.allowed_write_paths = roots.to_vec();
            }
            FilesystemPermission::Full => {
                sandbox.permissions.insert(Permission::Read);
                sandbox.permissions.insert(Permission::Write);
                sandbox.allowed_read_paths = vec![PathBuf::from("/")];
                sandbox.allowed_write_paths = vec![PathBuf::from("/")];
            }
        }

        if self.network {
            sandbox.allow_network = true;
            sandbox.permissions.insert(Permission::Network);
        }
        if self.env {
            sandbox.allow_env = true;
            sandbox.permissions.insert(Permission::Environment);
        }
        if !self.commands.is_empty() {
            sandbox.permissions.insert(Permission::Execute);
            for cmd in &self.commands {
                sandbox.allowed_commands.insert(cmd.clone());
            }
        }

        sandbox
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Permission;

    #[test]
    fn permissions_none_grants_no_filesystem() {
        let perms = PluginPermissions::default();
        let sb = perms.to_sandbox(&[PathBuf::from("/tmp")], 1000, 0);
        assert!(!sb.has_permission(Permission::Read));
        assert!(!sb.has_permission(Permission::Write));
        assert!(sb.allowed_read_paths.is_empty());
    }

    #[test]
    fn permissions_read_scopes_to_roots() {
        let perms = PluginPermissions {
            filesystem: FilesystemPermission::Read,
            ..Default::default()
        };
        let sb = perms.to_sandbox(&[PathBuf::from("/tmp")], 1000, 0);
        assert!(sb.has_permission(Permission::Read));
        assert!(!sb.has_permission(Permission::Write));
        assert_eq!(sb.allowed_read_paths, vec![PathBuf::from("/tmp")]);
        assert!(sb.allowed_write_paths.is_empty());
    }

    #[test]
    fn permissions_write_grants_read_and_write_scoped() {
        let perms = PluginPermissions {
            filesystem: FilesystemPermission::Write,
            env: true,
            commands: vec!["git".to_string()],
            ..Default::default()
        };
        let sb = perms.to_sandbox(&[PathBuf::from("/data")], 1000, 0);
        assert!(sb.has_permission(Permission::Read));
        assert!(sb.has_permission(Permission::Write));
        assert!(sb.has_permission(Permission::Environment));
        assert!(sb.can_execute("git"));
        assert!(!sb.can_execute("rm"));
    }
}
