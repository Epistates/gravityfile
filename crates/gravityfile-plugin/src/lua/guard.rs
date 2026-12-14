//! Cooperative execution limits for Lua states.
//!
//! One [`Guard`] watches a Lua state. It installs a *global* instruction-count
//! hook once, so coroutines (which inherit the global hook) are covered as well
//! as the main thread, and a Lua-side shim that stops `pcall`, `xpcall` and the
//! coroutine functions that catch errors from swallowing the interruption.
//!
//! This is cooperative. It interrupts Lua bytecode. It cannot interrupt a single
//! long native call, such as a pathological `string.find` pattern; only
//! killing the process does that, which is what the worker host does.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, VmState};
use tokio_util::sync::CancellationToken;

/// How often, in VM instructions, the hook looks at the clock.
const CHECK_EVERY: u32 = 2_000;

const NONE: u8 = 0;
const TIMED_OUT: u8 = 1;
const CANCELLED: u8 = 2;

pub(super) const TIMED_OUT_MESSAGE: &str = "plugin execution timed out";
pub(super) const CANCELLED_MESSAGE: &str = "plugin execution cancelled";

/// Why a guarded call was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Interrupt {
    TimedOut,
    Cancelled,
}

#[derive(Default)]
struct Armed {
    deadline: Option<Instant>,
    cancel: Option<CancellationToken>,
}

#[derive(Default)]
struct State {
    interrupt: AtomicU8,
    armed: Mutex<Armed>,
}

impl State {
    fn armed(&self) -> std::sync::MutexGuard<'_, Armed> {
        self.armed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// The result of a guarded call.
pub(super) enum Guarded<T> {
    Done(mlua::Result<T>),
    Interrupted(Interrupt),
}

/// Limits for one Lua state; clones share the same state.
#[derive(Clone)]
pub(super) struct Guard {
    state: Arc<State>,
}

/// Runs inside the Lua state, with the original functions captured as
/// upvalues out of the plugin's reach. `pcall`, `xpcall` and the coroutine
/// functions that return errors instead of raising them re-raise once the call
/// was interrupted. Plain Lua functions, so a coroutine can still yield through
/// them.
const SHIM: &str = r#"
local interrupted = ...
local pcall_, xpcall_ = pcall, xpcall
local resume_, close_ = coroutine.resume, coroutine.close
local function check(...)
  if interrupted() then error("plugin execution interrupted", 0) end
  return ...
end
pcall = function(f, ...) return check(pcall_(f, ...)) end
-- A message handler runs with hooks disabled when the error came from the
-- interruption itself, so a handler that loops would never be interrupted.
-- Once interrupted, the handler is not called.
xpcall = function(f, handler, ...)
  if type(handler) == "function" then
    local plugin_handler = handler
    handler = function(message)
      if interrupted() then return message end
      return plugin_handler(message)
    end
  end
  return check(xpcall_(f, handler, ...))
end
coroutine.resume = function(co, ...) return check(resume_(co, ...)) end
coroutine.close = function(co) return check(close_(co)) end
"#;

impl Guard {
    /// Install the hook and the shim. Call once, before any plugin code runs and
    /// after the standard libraries are loaded.
    pub(super) fn install(lua: &Lua) -> mlua::Result<Self> {
        let state = Arc::new(State::default());
        let hook_state = Arc::clone(&state);
        lua.set_global_hook(
            HookTriggers::new().every_nth_instruction(CHECK_EVERY),
            move |_lua, _debug| {
                let armed = hook_state.armed();
                if let Some(token) = &armed.cancel
                    && token.is_cancelled()
                {
                    hook_state.interrupt.store(CANCELLED, Ordering::Release);
                } else if armed.deadline.is_some_and(|d| Instant::now() >= d) {
                    let _ = hook_state.interrupt.compare_exchange(
                        NONE,
                        TIMED_OUT,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                drop(armed);
                match hook_state.interrupt.load(Ordering::Acquire) {
                    NONE => Ok(VmState::Continue),
                    CANCELLED => Err(mlua::Error::external(CANCELLED_MESSAGE)),
                    _ => Err(mlua::Error::external(TIMED_OUT_MESSAGE)),
                }
            },
        )?;
        let shim_state = Arc::clone(&state);
        let interrupted = lua.create_function(move |_, ()| {
            Ok(shim_state.interrupt.load(Ordering::Acquire) != NONE)
        })?;
        lua.load(SHIM)
            .set_name("=guard")
            .set_mode(mlua::chunk::ChunkMode::Text)
            .into_function()?
            .call::<()>(interrupted)?;
        Ok(Self { state })
    }

    /// Run `f` with the limits armed. A zero `timeout_ms` means no deadline.
    pub(super) fn run<T>(
        &self,
        timeout_ms: u64,
        cancel: Option<&CancellationToken>,
        f: impl FnOnce() -> mlua::Result<T>,
    ) -> Guarded<T> {
        {
            let mut armed = self.state.armed();
            armed.deadline = (timeout_ms > 0)
                .then(|| Instant::now().checked_add(Duration::from_millis(timeout_ms)))
                .flatten();
            armed.cancel = cancel.cloned();
            self.state.interrupt.store(NONE, Ordering::Release);
        }
        let result = f();
        let interrupt = self.state.interrupt.swap(NONE, Ordering::AcqRel);
        *self.state.armed() = Armed::default();
        match (interrupt, result) {
            (CANCELLED, _) => Guarded::Interrupted(Interrupt::Cancelled),
            (TIMED_OUT, Err(_)) => Guarded::Interrupted(Interrupt::TimedOut),
            (_, result) => Guarded::Done(result),
        }
    }
}
