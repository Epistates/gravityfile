//! Shared conversions between Lua values and the plugin [`Value`] type.
//!
//! Both the main [`LuaRuntime`](super::runtime::LuaRuntime) and the
//! [`LuaIsolatedContext`](super::isolate::LuaIsolatedContext) use these so the
//! two paths can't drift (an earlier copy in the isolate flattened Lua arrays
//! into objects, losing array structure).

use mlua::{Lua, Table, Value as LuaValue};

use crate::types::{PluginError, Value};

/// Deepest table nesting a conversion follows. A cyclic table hits this limit.
const MAX_DEPTH: usize = 32;
/// Most values (table entries and scalars) one conversion produces.
const MAX_NODES: usize = 100_000;

/// A Lua value that cannot become a [`Value`] within the conversion limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConvertError(pub(super) String);

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConvertError {}

impl From<ConvertError> for PluginError {
    fn from(error: ConvertError) -> Self {
        PluginError::ExecutionError {
            name: "lua".into(),
            message: error.0,
        }
    }
}

/// Convert a Lua value into the plugin [`Value`] type.
///
/// Tables whose keys are positive integers that fill their range densely become
/// [`Value::Array`]; all other tables become [`Value::Object`], keyed by the
/// string or number keys. Only raw table access is used, so conversion never
/// runs plugin code (`__index`, `__pairs`), and it is bounded: nesting deeper
/// than [`MAX_DEPTH`] (including any cycle) or more than [`MAX_NODES`] values is
/// an error rather than unbounded work or memory.
pub(super) fn lua_to_value(lua_val: LuaValue) -> Result<Value, ConvertError> {
    let mut budget = MAX_NODES;
    convert(lua_val, 0, &mut budget)
}

fn convert(lua_val: LuaValue, depth: usize, budget: &mut usize) -> Result<Value, ConvertError> {
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| ConvertError(format!("value has more than {MAX_NODES} entries")))?;
    Ok(match lua_val {
        LuaValue::Nil => Value::Null,
        LuaValue::Boolean(b) => Value::Bool(b),
        LuaValue::Integer(i) => Value::Integer(i),
        LuaValue::Number(n) => Value::Float(n),
        LuaValue::String(s) => Value::String(s.to_string_lossy()),
        LuaValue::Table(table) => {
            if depth >= MAX_DEPTH {
                return Err(ConvertError(format!(
                    "value is nested more than {MAX_DEPTH} levels deep (or is cyclic)"
                )));
            }
            convert_table(&table, depth, budget)?
        }
        _ => Value::Null,
    })
}

fn convert_table(table: &Table, depth: usize, budget: &mut usize) -> Result<Value, ConvertError> {
    // Raw iteration, bounded by the budget: the table cannot grow while we walk
    // it, but a huge one must not be walked to the end.
    let mut entries = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, value) = pair.map_err(|error| ConvertError(error.to_string()))?;
        if entries.len() >= *budget {
            return Err(ConvertError(format!(
                "value has more than {MAX_NODES} entries"
            )));
        }
        entries.push((key, value));
    }

    let mut max_index = 0i64;
    let mut indexed = 0usize;
    let sequence_like = !entries.is_empty()
        && entries.iter().all(|(key, _)| match key {
            LuaValue::Integer(i) if *i > 0 => {
                max_index = max_index.max(*i);
                indexed += 1;
                true
            }
            _ => false,
        });
    // Holes are tolerated (they become null), but a sparse table such as
    // `{1, [2^31] = 1}` is an object, not a two-billion-element array.
    if sequence_like && (max_index as u64) <= (indexed as u64).saturating_mul(2) {
        let mut items = vec![Value::Null; max_index as usize];
        for (key, value) in entries {
            if let LuaValue::Integer(i) = key {
                items[(i - 1) as usize] = convert(value, depth + 1, budget)?;
            }
        }
        return Ok(Value::Array(items));
    }

    let mut object = std::collections::HashMap::with_capacity(entries.len());
    for (key, value) in entries {
        let key = match key {
            LuaValue::String(s) => s.to_string_lossy(),
            LuaValue::Integer(i) => i.to_string(),
            LuaValue::Number(n) => n.to_string(),
            _ => continue,
        };
        object.insert(key, convert(value, depth + 1, budget)?);
    }
    Ok(Value::Object(object))
}

/// Convert a plugin [`Value`] into a Lua value.
pub(super) fn value_to_lua(lua: &Lua, val: &Value) -> mlua::Result<LuaValue> {
    match val {
        Value::Null => Ok(LuaValue::Nil),
        Value::Bool(b) => Ok(LuaValue::Boolean(*b)),
        Value::Integer(i) => Ok(LuaValue::Integer(*i)),
        Value::Float(f) => Ok(LuaValue::Number(*f)),
        Value::String(s) => Ok(LuaValue::String(lua.create_string(s)?)),
        Value::Array(arr) => {
            let table = lua.create_table()?;
            for (i, v) in arr.iter().enumerate() {
                table.set(i + 1, value_to_lua(lua, v)?)?;
            }
            Ok(LuaValue::Table(table))
        }
        Value::Object(obj) => {
            let table = lua.create_table()?;
            for (k, v) in obj {
                table.set(k.as_str(), value_to_lua(lua, v)?)?;
            }
            Ok(LuaValue::Table(table))
        }
        Value::Bytes(b) => Ok(LuaValue::String(lua.create_string(b)?)),
    }
}

/// A path as a Lua string. Lua strings are byte strings, so on Unix a path that
/// is not valid UTF-8 reaches the plugin exactly as it is on disk.
pub(super) fn path_to_lua(lua: &Lua, path: &std::path::Path) -> mlua::Result<mlua::LuaString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        lua.create_string(path.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        lua.create_string(path.to_string_lossy().as_ref())
    }
}

/// The hook's fields as a Lua table, with `type` set to its name.
pub(super) fn hook_to_lua(lua: &Lua, hook: &crate::Hook) -> mlua::Result<Table> {
    use crate::hooks::Field;
    let table = lua.create_table()?;
    table.set("type", hook.name())?;
    for (key, field) in hook.fields() {
        match field {
            Field::Path(path) => table.set(key, path_to_lua(lua, path)?)?,
            Field::Paths(paths) => {
                let list = lua.create_table_with_capacity(paths.len(), 0)?;
                for (index, path) in paths.iter().enumerate() {
                    list.raw_set(index + 1, path_to_lua(lua, path)?)?;
                }
                table.set(key, list)?;
            }
            Field::Text(text) => table.set(key, text)?,
            // Counts above 2^63 are not reachable; saturate rather than wrap.
            Field::Unsigned(number) => table.set(key, i64::try_from(number).unwrap_or(i64::MAX))?,
            Field::Flag(flag) => table.set(key, flag)?,
        }
    }
    Ok(table)
}

/// The hook context as a Lua table: `cwd`, `view_root` and `theme`, and every
/// value the host added, such as `selected_node`.
pub(super) fn context_to_lua(lua: &Lua, context: &crate::HookContext) -> mlua::Result<mlua::Table> {
    let table = lua.create_table()?;
    for (key, value) in &context.data {
        table.set(key.as_str(), value_to_lua(lua, value)?)?;
    }
    let paths = [("cwd", &context.cwd), ("view_root", &context.view_root)];
    for (key, path) in paths {
        if let Some(path) = path {
            table.set(key, path_to_lua(lua, path)?)?;
        }
    }
    if let Some(theme) = &context.theme {
        table.set("theme", theme.as_str())?;
    }
    Ok(table)
}
