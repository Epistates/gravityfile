//! Lua runtime implementation.

use std::collections::HashMap;
use std::path::Path;

use mlua::{Function, Lua, LuaOptions, MultiValue, Table, Value as LuaValue};

use crate::config::{PluginConfig, PluginMetadata};
use crate::hooks::{Hook, HookContext, HookResult, Notice, NoticeLevel};
use crate::runtime::{BoxFuture, HOOK_NAMES, IsolatedContext, PluginHandle, PluginRuntime};
use crate::sandbox::{Permission, SandboxConfig};
use crate::types::{PluginError, PluginResult, Value};

use super::bindings;
use super::convert::{ConvertError, context_to_lua, hook_to_lua, lua_to_value, value_to_lua};
use super::guard::{Guard, Guarded, Interrupt};
use super::isolate::LuaIsolatedContext;

/// A loaded Lua plugin.
struct LoadedLuaPlugin {
    /// Plugin name/id.
    name: String,

    /// The plugin's module table.
    module: mlua::RegistryKey,

    /// Plugin metadata.
    metadata: PluginMetadata,

    /// Hooks implemented by this plugin.
    hooks: Vec<String>,

    /// This plugin's limits: its time budget and the files it may read.
    sandbox: SandboxConfig,
}

/// Lua plugin runtime.
pub struct LuaRuntime {
    /// The main Lua state.
    lua: Lua,

    /// Interrupts runaway plugin code.
    guard: Guard,

    /// Loaded plugins by handle.
    plugins: HashMap<PluginHandle, LoadedLuaPlugin>,

    /// Next plugin handle ID.
    next_handle: usize,

    /// Runtime configuration.
    config: Option<PluginConfig>,

    /// The limits a plugin loaded without its own get.
    sandbox: SandboxConfig,

    /// Notices raised with `gf.notify` during the current hook call.
    notices: std::sync::Arc<std::sync::Mutex<Vec<Notice>>>,

    /// Whether the runtime has been initialized.
    initialized: bool,
}

fn setup_error(error: impl std::fmt::Display) -> PluginError {
    PluginError::LoadError {
        name: "lua".into(),
        message: error.to_string(),
    }
}

/// What a hook call produced, converted while the VM was still guarded.
struct HookOutcome {
    prevent_default: bool,
    stop_propagation: bool,
    value: Result<Option<Value>, ConvertError>,
}

fn truthy(value: &LuaValue) -> bool {
    !matches!(value, LuaValue::Nil | LuaValue::Boolean(false))
}

impl LuaRuntime {
    /// Create a new Lua runtime.
    ///
    /// Only the string, table, math, utf8 and coroutine libraries are loaded,
    /// and the base library's code-loading functions are removed: a plugin gets
    /// no `io`, `os`, `package`, `debug`, `require`, `load` or `dofile`, and
    /// only loads text chunks.
    pub fn new() -> PluginResult<Self> {
        let lua =
            Lua::new_with(super::sandboxed_stdlib(), LuaOptions::default()).map_err(setup_error)?;
        super::harden(&lua, |line| tracing::info!(target: "plugin", "{}", line))?;
        let guard = Guard::install(&lua).map_err(setup_error)?;
        Ok(Self {
            lua,
            guard,
            plugins: HashMap::new(),
            next_handle: 0,
            config: None,
            sandbox: SandboxConfig::default(),
            notices: Default::default(),
            initialized: false,
        })
    }

    /// Initialize the Lua runtime with the gravityfile API.
    fn init_api(&self) -> PluginResult<()> {
        let globals = self.lua.globals();

        // Create the 'gf' namespace (gravityfile API)
        let gf = self.lua.create_table().map_err(setup_error)?;
        gf.set("version", env!("CARGO_PKG_VERSION"))
            .map_err(setup_error)?;

        let logger = |level: tracing::Level| {
            self.lua.create_function(move |_, msg: String| {
                match level {
                    tracing::Level::WARN => tracing::warn!(target: "plugin", "{}", msg),
                    tracing::Level::ERROR => tracing::error!(target: "plugin", "{}", msg),
                    _ => tracing::info!(target: "plugin", "{}", msg),
                }
                Ok(())
            })
        };
        gf.set(
            "log_info",
            logger(tracing::Level::INFO).map_err(setup_error)?,
        )
        .map_err(setup_error)?;
        gf.set(
            "log_warn",
            logger(tracing::Level::WARN).map_err(setup_error)?,
        )
        .map_err(setup_error)?;
        gf.set(
            "log_error",
            logger(tracing::Level::ERROR).map_err(setup_error)?,
        )
        .map_err(setup_error)?;

        // gf.notify(message, level): shown by the explorer once the hook
        // returns. Bounded per call so a plugin cannot flood the screen.
        let notices = std::sync::Arc::clone(&self.notices);
        let notify = self
            .lua
            .create_function(move |_, (message, level): (String, Option<String>)| {
                let level = NoticeLevel::parse(level.as_deref().unwrap_or("info"));
                let mut notices = notices.lock().unwrap_or_else(|poison| poison.into_inner());
                if notices.len() < Notice::MAX_PER_CALL {
                    notices.push(Notice::new(level, &message));
                }
                Ok(())
            })
            .map_err(setup_error)?;
        gf.set("notify", notify).map_err(setup_error)?;

        globals.set("gf", gf).map_err(setup_error)?;
        Ok(())
    }

    /// The global environment one plugin runs in. Plugins share the state's
    /// libraries and `gf`, but not their globals, and each gets the `fs` its own
    /// sandbox allows, or none without the read permission.
    fn plugin_env(&self, sandbox: &SandboxConfig) -> PluginResult<Table> {
        let env = self.lua.create_table().map_err(setup_error)?;
        let metatable = self.lua.create_table().map_err(setup_error)?;
        metatable
            .raw_set("__index", self.lua.globals())
            .map_err(setup_error)?;
        env.set_metatable(Some(metatable)).map_err(setup_error)?;
        env.raw_set("_G", env.clone()).map_err(setup_error)?;
        if sandbox.has_permission(Permission::Read) {
            let fs = bindings::create_fs_api(&self.lua, Some(sandbox.clone()))?;
            env.raw_set("fs", fs).map_err(setup_error)?;
        }
        Ok(env)
    }

    fn load_with(
        &mut self,
        id: &str,
        source: &Path,
        sandbox: SandboxConfig,
    ) -> PluginResult<PluginHandle> {
        let code = crate::runtime::read_plugin_source(source)?;
        let env = self.plugin_env(&sandbox)?;

        // The top-level chunk is plugin code like any hook: it runs under the
        // deadline, as does finding the hooks the module defines, which can go
        // through the module's own metatable.
        let lua = &self.lua;
        let loaded = self.guard.run(sandbox.timeout_ms, None, || {
            let module: Table = lua
                .load(&code)
                .set_name(id)
                .set_mode(mlua::chunk::ChunkMode::Text)
                .set_environment(env)
                .eval()?;
            let mut hooks = vec![];
            for hook_name in HOOK_NAMES {
                if module.contains_key(*hook_name)? {
                    hooks.push(hook_name.to_string());
                }
            }
            let key = lua.create_registry_value(module)?;
            Ok((key, hooks))
        });
        let (key, hooks) = match loaded {
            Guarded::Done(Ok(loaded)) => loaded,
            Guarded::Done(Err(error)) => {
                return Err(PluginError::LoadError {
                    name: id.to_string(),
                    message: error.to_string(),
                });
            }
            Guarded::Interrupted(interrupt) => {
                return Err(interrupt_error(interrupt, id, sandbox.timeout_ms));
            }
        };

        let handle = PluginHandle::new(self.next_handle);
        self.next_handle += 1;

        // Metadata proper comes from plugin.toml; the runtime only knows the name.
        let metadata = PluginMetadata {
            name: id.to_string(),
            runtime: "lua".to_string(),
            ..Default::default()
        };

        self.plugins.insert(
            handle,
            LoadedLuaPlugin {
                name: id.to_string(),
                module: key,
                metadata,
                hooks,
                sandbox,
            },
        );

        Ok(handle)
    }

    fn plugin(&self, handle: PluginHandle) -> PluginResult<&LoadedLuaPlugin> {
        self.plugins
            .get(&handle)
            .ok_or_else(|| PluginError::NotFound {
                path: std::path::PathBuf::new(),
            })
    }
}

fn interrupt_error(interrupt: Interrupt, name: &str, timeout_ms: u64) -> PluginError {
    match interrupt {
        Interrupt::TimedOut => PluginError::Timeout {
            name: name.to_string(),
            timeout_ms,
        },
        Interrupt::Cancelled => PluginError::Cancelled {
            name: name.to_string(),
        },
    }
}

impl PluginRuntime for LuaRuntime {
    fn name(&self) -> &'static str {
        "lua"
    }

    fn file_extensions(&self) -> &'static [&'static str] {
        &[".lua"]
    }

    fn init(&mut self, config: &PluginConfig) -> PluginResult<()> {
        if self.initialized {
            return Ok(());
        }

        // Build a sandbox from plugin config settings. The default grants the
        // Read permission but no paths; wiring the configured roots is what makes
        // the filesystem API actually usable (and scoped).
        self.sandbox = SandboxConfig {
            timeout_ms: config.default_timeout_ms,
            max_memory: config.max_memory_mb.saturating_mul(1024 * 1024),
            allow_network: config.allow_network,
            allowed_read_paths: config.fs_read_roots.clone(),
            ..SandboxConfig::default()
        };

        // Bound memory on the shared Lua state so a runaway plugin can't OOM the
        // whole TUI. 0 means "unlimited" in our config; only set a real cap.
        if self.sandbox.max_memory > 0 {
            let _ = self.lua.set_memory_limit(self.sandbox.max_memory);
        }

        self.config = Some(config.clone());
        self.init_api()?;
        self.initialized = true;

        Ok(())
    }

    fn load_plugin(&mut self, id: &str, source: &Path) -> PluginResult<PluginHandle> {
        let sandbox = self.sandbox.clone();
        self.load_with(id, source, sandbox)
    }

    fn load_plugin_sandboxed(
        &mut self,
        id: &str,
        source: &Path,
        sandbox: &SandboxConfig,
    ) -> PluginResult<PluginHandle> {
        self.load_with(id, source, sandbox.clone())
    }

    fn unload_plugin(&mut self, handle: PluginHandle) -> PluginResult<()> {
        if let Some(plugin) = self.plugins.remove(&handle) {
            self.lua.remove_registry_value(plugin.module).ok();
        }
        Ok(())
    }

    fn get_metadata(&self, handle: PluginHandle) -> Option<&PluginMetadata> {
        self.plugins.get(&handle).map(|p| &p.metadata)
    }

    fn has_hook(&self, handle: PluginHandle, hook_name: &str) -> bool {
        self.plugins
            .get(&handle)
            .map(|p| p.hooks.iter().any(|hook| hook == hook_name))
            .unwrap_or(false)
    }

    fn call_hook_sync(
        &self,
        handle: PluginHandle,
        hook: &Hook,
        ctx: &HookContext,
    ) -> PluginResult<HookResult> {
        let take_notices = || {
            std::mem::take(
                &mut *self
                    .notices
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()),
            )
        };
        take_notices();
        let plugin = self.plugin(handle)?;
        let execution_error = |message: String| PluginError::ExecutionError {
            name: plugin.name.clone(),
            message,
        };

        // Building the arguments is host code and cannot hang.
        let hook_table =
            hook_to_lua(&self.lua, hook).map_err(|e| execution_error(e.to_string()))?;
        let context_table =
            context_to_lua(&self.lua, ctx).map_err(|e| execution_error(e.to_string()))?;

        // Finding the function, calling it and reading its answer are all
        // plugin-reachable (metatables, `__index`), so all of it is guarded.
        let hook_name = hook.name();
        let timeout_ms = plugin.sandbox.timeout_ms;
        let called = self.guard.run(timeout_ms, None, || {
            let module: Table = self.lua.registry_value(&plugin.module)?;
            let Ok(func) = module.get::<Function>(hook_name) else {
                return Ok(None);
            };
            let result: LuaValue = func.call((module.clone(), hook_table, context_table))?;
            Ok(Some(read_outcome(&result)))
        });
        let outcome = match called {
            Guarded::Done(Ok(Some(outcome))) => outcome,
            Guarded::Done(Ok(None)) => return Ok(HookResult::default()),
            Guarded::Done(Err(error)) => return Err(execution_error(error.to_string())),
            Guarded::Interrupted(interrupt) => {
                take_notices();
                return Err(interrupt_error(interrupt, &plugin.name, timeout_ms));
            }
        };

        let mut hook_result = HookResult::ok();
        hook_result.notices = take_notices();
        hook_result.prevent_default = outcome.prevent_default;
        hook_result.stop_propagation = outcome.stop_propagation;
        hook_result.value = outcome
            .value
            .map_err(|error| execution_error(error.to_string()))?;
        Ok(hook_result)
    }

    fn call_hook_async<'a>(
        &'a self,
        handle: PluginHandle,
        hook: &'a Hook,
        ctx: &'a HookContext,
    ) -> BoxFuture<'a, PluginResult<HookResult>> {
        // The Lua state is single-threaded, so the call runs inline. The
        // deadline guard interrupts Lua code, not a single long native call;
        // the worker process that normally hosts this runtime is what bounds
        // those, by being killed.
        Box::pin(async move { self.call_hook_sync(handle, hook, ctx) })
    }

    fn call_method<'a>(
        &'a self,
        handle: PluginHandle,
        method: &'a str,
        args: Vec<Value>,
    ) -> BoxFuture<'a, PluginResult<Value>> {
        Box::pin(async move {
            let plugin = self.plugin(handle)?;
            let execution_error = |message: String| PluginError::ExecutionError {
                name: plugin.name.clone(),
                message,
            };

            let lua_args: Vec<LuaValue> = args
                .iter()
                .map(|v| value_to_lua(&self.lua, v))
                .collect::<Result<_, _>>()
                .map_err(|e| execution_error(e.to_string()))?;

            let timeout_ms = plugin.sandbox.timeout_ms;
            let called = self.guard.run(timeout_ms, None, || {
                let module: Table = self.lua.registry_value(&plugin.module)?;
                let func: Function = module.get(method).map_err(|e| {
                    mlua::Error::external(format!("Method '{method}' not found: {e}"))
                })?;
                let result: LuaValue = func.call(MultiValue::from_vec(
                    std::iter::once(LuaValue::Table(module))
                        .chain(lua_args)
                        .collect(),
                ))?;
                Ok(lua_to_value(result))
            });
            match called {
                Guarded::Done(Ok(value)) => value.map_err(|e| execution_error(e.to_string())),
                Guarded::Done(Err(error)) => Err(execution_error(error.to_string())),
                Guarded::Interrupted(interrupt) => {
                    Err(interrupt_error(interrupt, &plugin.name, timeout_ms))
                }
            }
        })
    }

    fn create_isolated_context(
        &self,
        sandbox: &SandboxConfig,
    ) -> PluginResult<Box<dyn IsolatedContext>> {
        Ok(Box::new(LuaIsolatedContext::new(sandbox.clone())?))
    }

    fn loaded_plugins(&self) -> Vec<PluginHandle> {
        self.plugins.keys().copied().collect()
    }

    fn shutdown(&mut self) -> PluginResult<()> {
        self.plugins.clear();
        Ok(())
    }
}

/// Read a hook's returned table with raw access only, so a returned table's
/// metamethods cannot run plugin code after the guard is gone.
fn read_outcome(result: &LuaValue) -> HookOutcome {
    let mut outcome = HookOutcome {
        prevent_default: false,
        stop_propagation: false,
        value: Ok(None),
    };
    if let LuaValue::Table(table) = result {
        let flag = |key: &str| table.raw_get::<LuaValue>(key).is_ok_and(|v| truthy(&v));
        outcome.prevent_default = flag("prevent_default");
        outcome.stop_propagation = flag("stop_propagation");
        if let Ok(value) = table.raw_get::<LuaValue>("value")
            && !matches!(value, LuaValue::Nil)
        {
            outcome.value = lua_to_value(value).map(Some);
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{Hook, HookContext};
    use std::io::Write as _;

    fn load(rt: &mut LuaRuntime, source: &str) -> PluginHandle {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(source.as_bytes()).unwrap();
        rt.load_plugin("test", file.path()).unwrap()
    }

    #[test]
    fn notices_return_with_the_hook_result_bounded_and_per_call() {
        let mut rt = lua_runtime(1000);
        let handle = load(
            &mut rt,
            r#"
            local M = {}
            function M.on_startup(self, hook)
                gf.notify("started", "warn")
                gf.notify(string.rep("x", 2000))
                for i = 1, 20 do gf.notify("more " .. i, "error") end
            end
            function M.on_shutdown(self, hook) end
            return M
            "#,
        );
        let started = rt
            .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
            .unwrap();
        assert_eq!(started.notices.len(), Notice::MAX_PER_CALL);
        assert_eq!(
            started.notices[0],
            Notice::new(NoticeLevel::Warn, "started")
        );
        assert_eq!(started.notices[1].level, NoticeLevel::Info);
        assert_eq!(started.notices[1].message.len(), Notice::MAX_BYTES);
        let quiet = rt
            .call_hook_sync(handle, &Hook::OnShutdown, &HookContext::new())
            .unwrap();
        assert!(quiet.notices.is_empty(), "notices do not carry over");
    }

    #[test]
    fn hooks_receive_the_context() {
        let mut rt = lua_runtime(1000);
        let handle = load(
            &mut rt,
            r#"
            local M = {}
            function M.on_navigate(self, hook, ctx)
                return { value = ctx.view_root .. "|" .. ctx.theme .. "|" .. ctx.selected .. "|" .. hook.to }
            end
            return M
            "#,
        );
        let mut context = HookContext::new()
            .with_view_root("/home/me".into())
            .with_theme("nord");
        context.set("selected", "notes.txt");
        let hook = Hook::OnNavigate {
            from: "/home".into(),
            to: "/home/me".into(),
        };
        let result = rt.call_hook_sync(handle, &hook, &context).unwrap();
        assert_eq!(
            result.value,
            Some(Value::String("/home/me|nord|notes.txt|/home/me".into()))
        );
    }

    fn lua_runtime(timeout_ms: u64) -> LuaRuntime {
        let mut rt = LuaRuntime::new().unwrap();
        let cfg = PluginConfig {
            default_timeout_ms: timeout_ms,
            ..PluginConfig::default()
        };
        rt.init(&cfg).unwrap();
        rt
    }

    #[test]
    fn deadline_aborts_infinite_loop_hook() {
        let mut rt = lua_runtime(50);

        let mut file = tempfile::NamedTempFile::new().unwrap();
        // on_startup is a sync hook; the body loops forever and must be aborted
        // by the instruction-count deadline watchdog rather than hanging.
        write!(
            file,
            "local M = {{}}\nfunction M.on_startup(self, hook) while true do end end\nreturn M\n"
        )
        .unwrap();

        let handle = rt.load_plugin("loopy", file.path()).unwrap();
        assert!(rt.has_hook(handle, "on_startup"));

        let start = std::time::Instant::now();
        let res = rt.call_hook_sync(handle, &Hook::OnStartup, &HookContext::new());

        assert!(res.is_err(), "runaway hook should abort, got {res:?}");
        assert!(
            start.elapsed().as_secs() < 5,
            "watchdog should abort promptly, took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn normal_hook_runs_under_deadline() {
        let mut rt = lua_runtime(1000);

        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "local M = {{}}\nfunction M.on_startup(self, hook) return {{ handled = true }} end\nreturn M\n"
        )
        .unwrap();

        let handle = rt.load_plugin("calm", file.path()).unwrap();
        let res = rt
            .call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
            .unwrap();
        assert!(res.is_ok());
    }

    fn call(rt: &LuaRuntime, handle: PluginHandle) -> PluginResult<HookResult> {
        rt.call_hook_sync(handle, &Hook::OnStartup, &HookContext::new())
    }

    fn value_of(source: &str) -> PluginResult<Option<Value>> {
        let mut rt = lua_runtime(1000);
        let handle = load(
            &mut rt,
            &format!("return {{ on_startup = function() {source} end }}"),
        );
        call(&rt, handle).map(|result| result.value)
    }

    #[test]
    fn plugins_have_a_minimal_standard_library() {
        let mut rt = lua_runtime(1000);
        let handle = load(
            &mut rt,
            r#"return { on_startup = function()
                local missing = {}
                for _, name in ipairs({ "io", "os", "package", "debug", "require", "load",
                    "loadstring", "loadfile", "dofile", "collectgarbage" }) do
                    if _G[name] ~= nil then missing[#missing + 1] = name end
                end
                if string.dump ~= nil then missing[#missing + 1] = "string.dump" end
                if getmetatable("").__index ~= string then missing[#missing + 1] = "string metatable" end
                return { value = table.concat(missing, ",") }
            end }"#,
        );
        assert_eq!(
            call(&rt, handle).unwrap().value,
            Some(Value::String(String::new()))
        );
        let ok = value_of("print('hello', 1, nil, {}, true) return {value = type(print)}");
        assert_eq!(ok.unwrap(), Some(Value::String("function".into())));
    }

    #[test]
    fn text_chunks_only_binary_chunks_are_refused() {
        let rt = lua_runtime(1000);
        let dumped = rt
            .lua
            .load(&b"\x1bLua\x54\x00"[..])
            .set_mode(mlua::chunk::ChunkMode::Text)
            .exec();
        assert!(dumped.is_err());
    }

    #[test]
    fn plugins_do_not_share_globals_or_each_others_fs() {
        let mut rt = lua_runtime(1000);
        let first = load(
            &mut rt,
            "shared = 1 return { on_startup = function() shared = shared + 1 return { value = shared } end }",
        );
        let second = load(
            &mut rt,
            "return { on_startup = function() return { value = shared == nil } end }",
        );
        assert_eq!(call(&rt, first).unwrap().value, Some(Value::Integer(2)));
        assert_eq!(call(&rt, second).unwrap().value, Some(Value::Bool(true)));
        let mut denied = SandboxConfig::minimal();
        denied.timeout_ms = 1000;
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "return { on_startup = function() return { value = type(fs) } end }",
        )
        .unwrap();
        let handle = rt
            .load_plugin_sandboxed("blind", file.path(), &denied)
            .unwrap();
        assert_eq!(
            call(&rt, handle).unwrap().value,
            Some(Value::String("nil".into()))
        );
    }

    fn assert_interrupted(source: &str) {
        let mut rt = lua_runtime(100);
        let handle = load(
            &mut rt,
            &format!("return {{ on_startup = function() {source} end }}"),
        );
        let started = std::time::Instant::now();
        let result = call(&rt, handle);
        assert!(
            matches!(result, Err(PluginError::Timeout { .. })),
            "{source}: {result:?}"
        );
        assert!(
            started.elapsed().as_secs() < 5,
            "{source}: {:?}",
            started.elapsed()
        );
        // The runtime survives and runs the next call.
        let ok = load(
            &mut rt,
            "return { on_startup = function() return { value = 1 } end }",
        );
        assert_eq!(call(&rt, ok).unwrap().value, Some(Value::Integer(1)));
    }

    #[test]
    fn the_deadline_cannot_be_swallowed_by_pcall() {
        assert_interrupted("while true do pcall(function() while true do end end) end");
    }

    #[test]
    fn the_deadline_cannot_be_swallowed_by_xpcall() {
        assert_interrupted("while true do xpcall(function() while true do end end, print) end");
    }

    #[test]
    fn the_deadline_cannot_be_swallowed_by_a_looping_message_handler() {
        assert_interrupted(
            "while true do xpcall(function() error('x') end, function() while true do end end) end",
        );
    }

    #[test]
    fn the_deadline_reaches_into_coroutines() {
        assert_interrupted("coroutine.wrap(function() while true do end end)()");
        assert_interrupted(
            "local co = coroutine.create(function() while true do end end) while true do coroutine.resume(co) end",
        );
        assert_interrupted(
            "while true do local co = coroutine.wrap(function() pcall(function() while true do end end) end) co() end",
        );
    }

    #[test]
    fn a_coroutine_that_yields_through_pcall_still_works() {
        let value = value_of(
            "local co = coroutine.wrap(function() local ok, v = pcall(coroutine.yield, 1) return v end) \
             local first = co() local second = co(41) return { value = first + second }",
        );
        assert_eq!(value.unwrap(), Some(Value::Integer(42)));
    }

    #[test]
    fn top_level_code_runs_under_the_deadline() {
        let mut rt = lua_runtime(100);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, "while true do end").unwrap();
        let started = std::time::Instant::now();
        let error = rt.load_plugin("spin", file.path()).unwrap_err();
        assert!(matches!(error, PluginError::Timeout { .. }), "{error:?}");
        assert!(started.elapsed().as_secs() < 5);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "while true do pcall(function() while true do end end) end"
        )
        .unwrap();
        assert!(rt.load_plugin("spin2", file.path()).is_err());
        assert!(rt.loaded_plugins().is_empty());
    }

    #[test]
    fn hooks_found_through_a_metatable_run_under_the_deadline_too() {
        // Looking up which hooks a module defines goes through its __index.
        let mut rt = lua_runtime(100);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "return setmetatable({{}}, {{ __index = function() while true do end end }})"
        )
        .unwrap();
        let started = std::time::Instant::now();
        let error = rt.load_plugin("meta", file.path()).unwrap_err();
        assert!(matches!(error, PluginError::Timeout { .. }), "{error:?}");
        assert!(started.elapsed().as_secs() < 5);
        // Calling one later does too: the lookup loops only once armed.
        let handle = load(
            &mut rt,
            "local armed = false \
             return setmetatable({ on_startup = function() armed = true return {} end }, \
             { __index = function(_, key) if armed and key == 'on_shutdown' then while true do end end end })",
        );
        let started = std::time::Instant::now();
        assert!(call(&rt, handle).is_ok());
        let _ = rt.call_hook_sync(handle, &Hook::OnShutdown, &HookContext::new());
        assert!(started.elapsed().as_secs() < 5);
    }

    #[test]
    fn results_are_converted_without_running_plugin_code() {
        // __index and __pairs would loop forever if conversion ever called them.
        let value = value_of(
            "local t = setmetatable({}, { __index = function() while true do end end, \
             __pairs = function() while true do end end, __len = function() while true do end end }) \
             t.a = 1 return { value = t }",
        );
        assert_eq!(
            value.unwrap(),
            Some(Value::Object([("a".to_string(), Value::Integer(1))].into()))
        );
    }

    #[test]
    fn cyclic_and_deeply_nested_results_are_errors_not_overflows() {
        let cyclic = value_of("local t = {} t.self = t return { value = t }");
        assert!(
            matches!(cyclic, Err(PluginError::ExecutionError { .. })),
            "{cyclic:?}"
        );
        let deep = value_of("local t = {} for i = 1, 100 do t = { t } end return { value = t }");
        assert!(deep.is_err());
        let shallow = value_of("local t = {} for i = 1, 20 do t = { t } end return { value = t }");
        assert!(shallow.is_ok());
    }

    #[test]
    fn sparse_tables_are_objects_and_holes_stay_small() {
        let sparse = value_of("return { value = { 1, [2^31] = 1 } }").unwrap();
        let Some(Value::Object(object)) = sparse else {
            panic!("a sparse table must not become a two-billion element array");
        };
        assert_eq!(object.len(), 2);
        let holey = value_of("return { value = { 1, nil, 3 } }").unwrap();
        assert_eq!(
            holey,
            Some(Value::Array(vec![
                Value::Integer(1),
                Value::Null,
                Value::Integer(3)
            ]))
        );
        let many = value_of("local t = {} for i = 1, 200000 do t[i] = i end return { value = t }");
        assert!(many.is_err(), "more entries than the conversion budget");
    }

    #[test]
    fn a_hook_that_returns_nothing_has_no_value() {
        assert_eq!(value_of("return {}").unwrap(), None);
        assert_eq!(value_of("return nil").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_reach_the_hook_as_their_raw_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let mut rt = lua_runtime(1000);
        let handle = load(
            &mut rt,
            "return { on_delete_start = function(self, hook) \
               return { value = hook.items[1], prevent_default = hook.items[1]:find('%.git$') ~= nil } end }",
        );
        let odd =
            std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/w/\xff\xfe/.git".to_vec()));
        let hook = Hook::OnDeleteStart {
            items: vec![odd],
            use_trash: false,
        };
        let result = rt
            .call_hook_sync(handle, &hook, &HookContext::new())
            .unwrap();
        assert!(result.prevent_default);
        // Values cross as text, so the raw bytes come back lossy here.
        assert!(result.value.unwrap().as_str().unwrap().ends_with("/.git"));
    }
}
