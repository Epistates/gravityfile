//! Isolated Lua context for async plugin execution.
//!
//! This provides a lightweight, isolated Lua environment for running
//! async plugins (previewers, analyzers) safely in background tasks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mlua::{Lua, LuaOptions, Value as LuaValue};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::runtime::{BoxFuture, IsolatedContext};
use crate::sandbox::SandboxConfig;
use crate::types::{PluginError, PluginResult, Value};

use super::bindings;
use super::convert::{lua_to_value, value_to_lua};
use super::guard::{Guard, Guarded, Interrupt};

/// How long past the deadline a call may take to notice it has been
/// interrupted before the context is given up on.
const GRACE: Duration = Duration::from_millis(250);

fn poisoned_error() -> PluginError {
    PluginError::ExecutionError {
        name: "isolate".into(),
        message: "this context was abandoned after a timeout; create a new one".into(),
    }
}

/// An isolated Lua context with limited API access.
pub struct LuaIsolatedContext {
    lua: Arc<Lua>,
    guard: Guard,
    sandbox: SandboxConfig,
    /// Serializes VM access. The guard is global to the Lua state, so
    /// concurrent executions would clobber each other.
    vm_lock: Arc<Mutex<()>>,
    /// Set when a call outlived its deadline. The thread running it may be
    /// stuck in native code, holding the VM, so the context is never reused.
    poisoned: Arc<AtomicBool>,
}

impl LuaIsolatedContext {
    /// Create a new isolated Lua context.
    pub fn new(sandbox: SandboxConfig) -> PluginResult<Self> {
        let lua = Lua::new_with(super::sandboxed_stdlib(), LuaOptions::default()).map_err(|e| {
            PluginError::LoadError {
                name: "isolate".into(),
                message: format!("Failed to create sandboxed Lua state: {e}"),
            }
        })?;

        // Set memory limit if configured
        if sandbox.max_memory > 0 {
            let _ = lua.set_memory_limit(sandbox.max_memory);
        }

        super::harden(
            &lua,
            |line| tracing::info!(target: "plugin_isolate", "{}", line),
        )?;
        let setup = |e: mlua::Error| PluginError::LoadError {
            name: "isolate".into(),
            message: e.to_string(),
        };
        let guard = Guard::install(&lua).map_err(setup)?;

        let globals = lua.globals();

        // Add basic 'gf' namespace
        let gf = lua.create_table().map_err(setup)?;

        gf.set("version", env!("CARGO_PKG_VERSION")).ok();

        // Add logging (safe)
        let log_info = lua
            .create_function(|_, msg: String| {
                tracing::info!(target: "plugin_isolate", "{}", msg);
                Ok(())
            })
            .map_err(setup)?;
        gf.set("log_info", log_info).ok();

        globals.set("gf", gf).ok();

        // Add 'fs' if read permission is granted
        if sandbox.has_permission(crate::sandbox::Permission::Read) {
            let fs = bindings::create_fs_api(&lua, Some(sandbox.clone()))?;
            globals.set("fs", fs).ok();
        }

        drop(globals);

        Ok(Self {
            lua: Arc::new(lua),
            guard,
            sandbox,
            vm_lock: Arc::new(Mutex::new(())),
            poisoned: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Run `job` on a blocking thread under the context's VM lock.
    ///
    /// The deadline covers waiting for the lock as well as running: a call
    /// queued behind a stuck one times out on its own. The guard interrupts Lua
    /// code at the deadline; the wall-clock timeout around the blocking task,
    /// slightly later, bounds a call stuck in a native function the guard cannot
    /// reach, and abandons the context.
    async fn run_guarded<T, F>(&self, cancel: CancellationToken, job: F) -> PluginResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Lua) -> mlua::Result<T> + Send + 'static,
    {
        if self.poisoned.load(Ordering::Acquire) {
            return Err(poisoned_error());
        }
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled {
                name: "isolate".into(),
            });
        }

        let timeout_ms = self.sandbox.timeout_ms;
        let started = Instant::now();
        let deadline = (timeout_ms > 0).then(|| started + Duration::from_millis(timeout_ms));
        let timed_out = || PluginError::Timeout {
            name: "isolate".into(),
            timeout_ms,
        };
        let cancelled = || PluginError::Cancelled {
            name: "isolate".into(),
        };

        // Dropping this future cancels the job still running on its thread.
        let job_cancel = cancel.child_token();
        let _cancel_on_drop = job_cancel.clone().drop_guard();

        let lock = Arc::clone(&self.vm_lock).lock_owned();
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancelled()),
            () = sleep_until(deadline) => return Err(timed_out()),
            permit = lock => permit,
        };
        if self.poisoned.load(Ordering::Acquire) {
            return Err(poisoned_error());
        }

        let lua = Arc::clone(&self.lua);
        let guard = self.guard.clone();
        let remaining_ms = deadline.map_or(0, |deadline| {
            u64::try_from(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            )
            .unwrap_or(u64::MAX)
            .max(1)
        });
        let thread_cancel = job_cancel.clone();
        let mut handle = tokio::task::spawn_blocking(move || {
            // Held for the whole VM call so no other execution can arm the
            // shared guard.
            let _permit = permit;
            guard.run(remaining_ms, Some(&thread_cancel), || job(&lua))
        });

        let joined = tokio::select! {
            biased;
            joined = &mut handle => joined,
            () = cancel.cancelled() => {
                // The guard notices the cancellation within a few thousand
                // instructions. Only a call stuck in native code outlasts that.
                match tokio::time::timeout(GRACE, &mut handle).await {
                    Ok(joined) => joined,
                    Err(_) => {
                        self.poisoned.store(true, Ordering::Release);
                        return Err(cancelled());
                    }
                }
            }
            () = sleep_until(deadline.map(|deadline| deadline + GRACE)) => {
                self.poisoned.store(true, Ordering::Release);
                return Err(timed_out());
            }
        };

        match joined {
            Ok(Guarded::Done(Ok(value))) => Ok(value),
            Ok(Guarded::Done(Err(error))) => Err(PluginError::ExecutionError {
                name: "isolate".into(),
                message: error.to_string(),
            }),
            Ok(Guarded::Interrupted(Interrupt::Cancelled)) => Err(cancelled()),
            Ok(Guarded::Interrupted(Interrupt::TimedOut)) => {
                // The error unwound cleanly, but a timed-out plugin is not
                // trusted with more work, as in a worker process.
                self.poisoned.store(true, Ordering::Release);
                Err(timed_out())
            }
            Err(error) => Err(PluginError::ExecutionError {
                name: "isolate".into(),
                message: format!("plugin task failed: {error}"),
            }),
        }
    }
}

/// Sleep until `deadline`, or forever without one.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

impl IsolatedContext for LuaIsolatedContext {
    fn execute<'a>(
        &'a self,
        code: &'a [u8],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, PluginResult<Value>> {
        Box::pin(async move {
            let code = std::str::from_utf8(code)
                .map_err(|e| PluginError::ExecutionError {
                    name: "isolate".into(),
                    message: format!("Invalid UTF-8 in code: {e}"),
                })?
                .to_owned();

            self.run_guarded(cancel, move |lua| {
                let value = lua
                    .load(&code)
                    .set_mode(mlua::chunk::ChunkMode::Text)
                    .eval::<LuaValue>()?;
                lua_to_value(value).map_err(mlua::Error::external)
            })
            .await
        })
    }

    fn call_function<'a>(
        &'a self,
        name: &'a str,
        args: Vec<Value>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, PluginResult<Value>> {
        Box::pin(async move {
            let name = name.to_owned();

            self.run_guarded(cancel, move |lua| {
                let func: mlua::Function = lua.globals().get(&*name).map_err(|e| {
                    mlua::Error::external(format!("Function '{name}' not found: {e}"))
                })?;
                let lua_args: Vec<LuaValue> = args
                    .iter()
                    .map(|value| value_to_lua(lua, value))
                    .collect::<Result<_, _>>()?;
                let value: LuaValue = func.call(mlua::MultiValue::from_vec(lua_args))?;
                lua_to_value(value).map_err(mlua::Error::external)
            })
            .await
        })
    }

    fn set_global(&mut self, name: &str, value: Value) -> PluginResult<()> {
        let _idle = self.idle()?;
        let lua_val = value_to_lua(&self.lua, &value).map_err(|e| PluginError::ExecutionError {
            name: "isolate".into(),
            message: e.to_string(),
        })?;

        self.lua
            .globals()
            .set(name, lua_val)
            .map_err(|e| PluginError::ExecutionError {
                name: "isolate".into(),
                message: e.to_string(),
            })?;

        Ok(())
    }

    fn get_global(&self, name: &str) -> PluginResult<Value> {
        let _idle = self.idle()?;
        let val: LuaValue =
            self.lua
                .globals()
                .get(name)
                .map_err(|e| PluginError::ExecutionError {
                    name: "isolate".into(),
                    message: e.to_string(),
                })?;

        lua_to_value(val).map_err(Into::into)
    }
}

impl LuaIsolatedContext {
    /// The VM lock, if no call holds it. Reading and writing globals must not
    /// block behind a call that is still running, or stuck.
    fn idle(&self) -> PluginResult<tokio::sync::MutexGuard<'_, ()>> {
        if self.poisoned.load(Ordering::Acquire) {
            return Err(poisoned_error());
        }
        self.vm_lock
            .try_lock()
            .map_err(|_| PluginError::ExecutionError {
                name: "isolate".into(),
                message: "the context is busy running code".into(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(timeout_ms: u64) -> LuaIsolatedContext {
        let mut sandbox = SandboxConfig::minimal();
        sandbox.timeout_ms = timeout_ms;
        LuaIsolatedContext::new(sandbox).unwrap()
    }

    #[tokio::test]
    async fn execute_returns_converted_values() {
        let context = context(1_000);
        let value = context
            .execute(b"return {1, 2, 3}", CancellationToken::new())
            .await
            .unwrap();

        assert!(matches!(value, Value::Array(values) if values.len() == 3));
    }

    #[tokio::test]
    async fn execute_honors_precancellation() {
        let context = context(1_000);
        let token = CancellationToken::new();
        token.cancel();

        let error = context.execute(b"return 1", token).await.unwrap_err();
        assert!(matches!(error, PluginError::Cancelled { .. }));
    }

    #[tokio::test]
    async fn call_function_aborts_runaway_code() {
        let context = context(50);
        context
            .execute(
                b"function runaway() while true do end end",
                CancellationToken::new(),
            )
            .await
            .unwrap();

        let error = context
            .call_function("runaway", vec![], CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(error, PluginError::Timeout { .. }));
    }

    #[tokio::test]
    async fn zero_timeout_allows_finite_execution() {
        let context = context(0);
        let value = context
            .execute(b"return 40 + 2", CancellationToken::new())
            .await
            .unwrap();

        assert!(matches!(value, Value::Integer(42)));
    }

    #[tokio::test]
    async fn pcall_and_coroutines_cannot_outlive_the_deadline() {
        for code in [
            "while true do pcall(function() while true do end end) end",
            "coroutine.wrap(function() while true do end end)()",
            "while true do xpcall(function() error('x') end, function() while true do end end) end",
        ] {
            let context = context(100);
            let started = Instant::now();
            let error = context
                .execute(code.as_bytes(), CancellationToken::new())
                .await
                .unwrap_err();
            assert!(
                matches!(error, PluginError::Timeout { .. }),
                "{code}: {error:?}"
            );
            assert!(started.elapsed() < Duration::from_secs(3), "{code}");
        }
    }

    #[tokio::test]
    async fn a_timed_out_context_is_abandoned() {
        let context = context(50);
        let error = context
            .execute(b"while true do end", CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(error, PluginError::Timeout { .. }));
        // Nothing else runs in it, and nothing waits on it.
        let started = Instant::now();
        for _ in 0..3 {
            let error = context
                .execute(b"return 1", CancellationToken::new())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("abandoned"), "{error}");
        }
        assert!(context.get_global("x").is_err());
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn cancelling_a_call_queued_behind_another_returns_at_once() {
        let context = Arc::new(context(5_000));
        let busy = {
            let context = Arc::clone(&context);
            tokio::spawn(async move {
                context
                    .execute(b"while true do end", CancellationToken::new())
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let cancel = CancellationToken::new();
        let waiting = context.execute(b"return 1", cancel.clone());
        tokio::pin!(waiting);
        let started = Instant::now();
        tokio::select! {
            _ = &mut waiting => panic!("must wait for the running call"),
            () = tokio::time::sleep(Duration::from_millis(100)) => cancel.cancel(),
        }
        let error = waiting.await.unwrap_err();
        assert!(matches!(error, PluginError::Cancelled { .. }), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        // Reading a global does not wait for the running call either.
        assert!(
            context
                .get_global("x")
                .unwrap_err()
                .to_string()
                .contains("busy")
        );
        busy.abort();
    }

    #[tokio::test]
    async fn dropping_a_call_stops_the_code_it_started() {
        let context = context(10_000);
        {
            let call = context.execute(b"while true do end", CancellationToken::new());
            let _ = tokio::time::timeout(Duration::from_millis(100), call).await;
        }
        // The abandoned loop is cancelled; the VM frees up promptly.
        let value = tokio::time::timeout(
            Duration::from_secs(3),
            context.execute(b"return 7", CancellationToken::new()),
        )
        .await
        .expect("the abandoned call released the VM")
        .unwrap();
        assert!(matches!(value, Value::Integer(7)));
    }
}
