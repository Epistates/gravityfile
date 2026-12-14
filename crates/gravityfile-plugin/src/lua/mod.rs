//! Lua plugin runtime implementation.
//!
//! This module provides a Lua scripting runtime using mlua (Lua 5.4).
//! It follows patterns from Yazi's plugin system with two-stage initialization.

mod bindings;
mod convert;
mod guard;
mod isolate;
mod runtime;

pub use runtime::LuaRuntime;

use mlua::{Lua, StdLib, Value as LuaValue};

use crate::types::{PluginError, PluginResult};

/// Standard libraries a plugin may use.
///
/// This is a whitelist, not a blocklist: `io`, `os`, `package` and `debug` are
/// never loaded into the VM at all. Nil-ing those globals after the fact left
/// them reachable through any reference already captured (notably
/// `package.loaded`).
pub(crate) fn sandboxed_stdlib() -> StdLib {
    StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::UTF8 | StdLib::COROUTINE
}

/// Base-library functions that load or execute new code, or that let a plugin
/// disturb the host's memory accounting. The base library is always present, so
/// these are removed explicitly.
const DENIED_BASE_GLOBALS: &[&str] = &[
    "load",
    "loadstring",
    "loadfile",
    "dofile",
    "require",
    "collectgarbage",
];

/// Finish sandboxing a state made with [`sandboxed_stdlib`]: remove the denied
/// base functions and `string.dump`, and replace `print`.
///
/// Stock `print` writes to the process's stdout, which is the TUI's alternate
/// screen, or the worker's frame pipe. `print` here goes to `log` instead.
pub(crate) fn harden(lua: &Lua, log: fn(&str)) -> PluginResult<()> {
    let setup = |error: mlua::Error| PluginError::LoadError {
        name: "lua".into(),
        message: error.to_string(),
    };
    let globals = lua.globals();
    for name in DENIED_BASE_GLOBALS {
        globals.set(*name, LuaValue::Nil).map_err(setup)?;
    }
    let print = lua
        .create_function(move |_, args: mlua::Variadic<LuaValue>| {
            let line = args
                .iter()
                .map(|value| match value {
                    LuaValue::String(text) => text.to_string_lossy().to_string(),
                    LuaValue::Nil => "nil".to_string(),
                    LuaValue::Boolean(flag) => flag.to_string(),
                    LuaValue::Integer(number) => number.to_string(),
                    LuaValue::Number(number) => number.to_string(),
                    other => format!("<{}>", other.type_name()),
                })
                .collect::<Vec<_>>()
                .join("\t");
            log(&line);
            Ok(())
        })
        .map_err(setup)?;
    globals.set("print", print).map_err(setup)?;
    // Bytecode is never loaded (there is no `load`), and is not extractable.
    if let Ok(string_table) = globals.get::<mlua::Table>("string") {
        string_table.set("dump", LuaValue::Nil).map_err(setup)?;
    }
    Ok(())
}
