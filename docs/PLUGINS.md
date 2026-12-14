# Plugins

The explorer runs Lua 5.4 plugins. Each plugin can react to what happens in
the explorer, show a message, and refuse a delete.

Every plugin runs in a supervised worker process. A call has a deadline,
messages between the worker and the explorer are size-limited, and a plugin
that hangs or crashes is stopped without affecting the explorer.

## Installing

Put the plugin in the plugin directory:

- Linux and macOS: `${XDG_CONFIG_HOME:-~/.config}/gravityfile/plugins/`
- Windows: `%AppData%\gravityfile\plugins`
- With `GRAVITYFILE_HOME` set: `$GRAVITYFILE_HOME/config/plugins/`

A plugin is either:

- a single `.lua` file, such as `plugins/guard.lua`, named for its file
  (`guard`); or
- a directory with a `plugin.toml` and the script it names, such as
  `plugins/guard/plugin.toml` and `plugins/guard/main.lua`. Use this to ask for
  different permissions, hooks or a minimum version.

Names are 1 to 64 letters, digits, `_` or `-`. Hidden entries (starting with
`.`) and other files are ignored. Plugins load in name order.

Plugins load in the background when the explorer starts, so a slow or broken
plugin does not delay it. If one cannot be loaded, the status line says which
and why, and the rest still load. A plugin whose name is in `disabled` (see
[Settings](#settings)) is skipped without a message.

### `plugin.toml`

Only `name` is required.

```toml
name = "guard"                 # the plugin's name
version = "0.1.0"
description = "Protects .git directories"
author = "Ada"
url = "https://example.com/guard"
runtime = "lua"                # the only runtime
entry = "main.lua"             # the script, inside this directory
min_version = "0.4"            # refuse to load on an older gravityfile
dependencies = ["other"]       # plugins that must load too

[hooks]                        # optional: receive only these hooks
on_delete_start = true

[permissions]
filesystem = "read"            # "none" or "read" (the default)
```

- `min_version` is a dotted number such as `0.4` or `1.2.3`. An older
  gravityfile refuses the plugin and says so.
- `dependencies` are plugin names. If one does not load, the plugin that needs
  it is unloaded and reported.
- `[hooks]`: when it names hooks, the plugin receives only those it also
  defines. Without it, the plugin receives every hook it defines.
- `filesystem`: `"read"` gives the plugin the `fs` API below, limited to the
  scanned directory. `"none"` removes `fs`. `"write"` and `"full"` are accepted
  but give no more than `"read"`: plugins have no way to write files, and
  nothing a plugin asks for reaches outside the scanned directory.
- `network`, `commands` and `env` under `[permissions]` are reserved. Plugins
  have no network, command or environment access, whatever they ask for.
- `kind` is one of `analyzer`, `previewer`, `action`, `renderer`, `filter` or
  `hook`. It is a label and changes nothing.

## Settings

In `settings.toml`:

```toml
[plugins]
enabled = true          # false turns plugins off
disabled = ["noisy"]    # plugin names that are not loaded
timeout_ms = 5000       # how long one call to a plugin may take
max_memory_mb = 256     # memory per plugin; 0 is unlimited
```

## Writing a plugin

A plugin returns a table of hook functions. Each is called with the plugin
table, the hook's fields, and the context:

```lua
return {
  on_scan_complete = function(self, hook, ctx)
    gf.notify(string.format("%d files, %d bytes", hook.total_files, hook.total_size))
  end,

  -- Awaited before deleting; returning prevent_default stops the delete.
  on_delete_start = function(self, hook, ctx)
    for _, path in ipairs(hook.items) do
      if path:match("/%.git$") then
        gf.notify("Not deleting " .. path, "error")
        return { prevent_default = true }
      end
    end
  end,
}
```

See [`examples/plugins/lua/guard.lua`](../examples/plugins/lua/guard.lua).

A hook may return a table with:

- `prevent_default = true` to refuse the action (only `on_delete_start` can);
- `stop_propagation = true` to keep later plugins from seeing the event (not for
  `on_delete_start`: every plugin is asked before a delete);
- `value`: any value, for the host.

A value may nest up to 32 levels and hold up to 100,000 entries. A table whose
integer keys are not dense (`{1, [2^31] = 1}`) becomes an object, not an array.
A longer, deeper or cyclic value is an error in the hook.

Each plugin gets its own global variables. Plugins share the standard
libraries and `gf`.

## Hooks

| Hook | Fields | When |
|---|---|---|
| `on_startup` | | The explorer opened |
| `on_navigate` | `from`, `to` | The explorer moved to another directory |
| `on_scan_start` | `path` | A full scan started |
| `on_scan_complete` | `path`, `total_files`, `total_dirs`, `total_size` | A full scan finished |
| `on_scan_error` | `path`, `error` | A full scan failed |
| `on_delete_start` | `items`, `use_trash` | Before deleting; can refuse |
| `on_delete_complete` | `deleted`, `failed`, `bytes_freed` | A delete finished |
| `on_copy_complete` | `succeeded`, `failed`, `bytes_copied` | A copy finished |
| `on_move_complete` | `succeeded`, `failed` | A move finished |
| `on_rename_complete` | `source`, `new_path` | An entry was renamed |
| `on_duplicates_found` | `group_count`, `wasted_bytes` | Duplicate analysis finished |
| `on_age_analysis_complete` | `stale_dirs`, `files`, `average_age_secs` | Age analysis finished |
| `on_shutdown` | | The explorer is closing |

`hook.type` is the hook's name. Paths are strings of the exact bytes on disk,
so a file name that is not valid UTF-8 reaches the plugin unchanged; patterns
such as `path:match("/%.git$")` still work.

### How hooks run

Hooks run in the background and never hold up the explorer, with two
exceptions. `on_delete_start` is awaited, because a plugin can refuse the
delete by returning `{ prevent_default = true }`. `on_shutdown` is awaited so
plugins can finish before the explorer exits. Both are bounded by the call's
deadline.

Calls to one plugin are served one at a time, in the order they arrived. Two
events close together, such as `on_startup` and `on_scan_start`, both run: the
second waits for the first.

- A plugin may have 16 calls waiting. When it is further behind than that, new
  observer hooks are dropped (and logged) rather than queued without limit.
- `on_navigate` calls that are still waiting when a newer one arrives are
  dropped: the plugin sees where the explorer is now, not each step.
- `on_delete_start` jumps ahead of waiting observer hooks.
- The deadline of a call starts when it begins to run, not when it queues.

A delete only proceeds when every plugin that defines `on_delete_start` has
answered without objecting. A plugin that errors, times out, is stopped or
cannot be reached counts as not agreeing: the delete is blocked, and the status
line says which plugin and why. No plugin can stop the others from being asked.

The context `ctx` has:

- `cwd`: the scanned directory
- `view_root`: the directory being viewed
- `theme`: the colour theme's name
- `selected_node`: the selected entry's `path`, `name`, `kind`, `size`,
  `timestamps`, `git_status` and `child_count`, when something is selected

## API

### `gf`

- `gf.notify(message, level)`: show `message` in the status line, prefixed
  with the plugin's name. `level` is `"info"` (the default), `"warn"` or
  `"error"`. A hook call can raise at most 8 messages, each up to 500 bytes.
- `gf.log_info(message)`, `gf.log_warn(message)`, `gf.log_error(message)`:
  write to the log file given by `--log-file`.
- `gf.version`: the gravityfile version.

`print` goes to the log file too; it never reaches the screen.

### `fs`

Present for plugins with `filesystem = "read"` (the default). Files below the
scanned directory can be read, up to a size limit; anything else is refused,
including a sibling directory whose name starts with the scanned directory's.

- `fs.read(path, limit)`: up to `limit` bytes as text. Bytes that are not valid
  UTF-8 become U+FFFD, and a character cut by `limit` is left out. `fs.read_bytes(path, limit)`
  returns the bytes unchanged.
- Without `limit`, a file larger than the size limit (10 MB) is refused; with a
  smaller `limit`, the start of any file can be read.
- Only regular files can be read; a FIFO or device is refused at once.
- `fs.exists(path)`, `fs.is_dir(path)`, `fs.is_file(path)`
- `fs.metadata(path)`: `size`, `is_dir`, `is_file`, `is_symlink`,
  `readonly`, `modified`, `created`
- `fs.extension(path)`, `fs.filename(path)`, `fs.parent(path)`,
  `fs.join(...)`

## What plugins can do

Plugins run with only the `string`, `table`, `math`, `utf8` and `coroutine`
libraries. There is no `io`, `os`, `debug`, `package`, `require`, `load`,
`dofile` or `collectgarbage`, and only text source is loaded, never bytecode.
A plugin cannot write files, run programs or open connections, and can read
files only through `fs`, below the scanned directory.

### Limits

- **Time.** A call that takes longer than the timeout (5 seconds by default) is
  stopped. The real limit is the worker process: when the deadline passes, the
  explorer kills it, whatever it is doing. That includes the plugin's top-level
  code, which runs when the plugin loads. Inside the worker the deadline also
  interrupts Lua code (loops, `pcall` and `coroutine` included) a few thousand
  instructions after it passes. There is no instruction budget; the limit is
  time.
- **Failure and restart.** An ordinary error in a plugin, such as indexing a nil
  value, fails that one call and leaves the plugin running with its state. A
  timeout stops the worker; the next call starts a fresh one from the plugin's
  source, with the plugin's state reset. Restarts back off (0.1 second, doubling
  to 5 seconds), and a plugin that fails 6 times in a row without a good call
  between is given up on until it is reloaded or the explorer restarts.
- **Memory.** Each plugin is limited to `max_memory_mb`.
- **Messages.** Messages between the worker and the explorer are limited to
  4 MiB, and a hook's notices to the limits above.
- **Orphans.** A worker whose explorer is killed ends by itself within a
  second, even if its plugin is in a loop.

These restrictions apply within Lua, inside a separate process; they are not
operating-system confinement. Install only plugins you trust.

### Using the library without the worker

`gravityfile_plugin::lua::LuaRuntime`, which the worker runs, can also be used
in the host's own process. There the deadline interrupts Lua code, including
`pcall` loops, coroutines and load-time code, but cannot interrupt one long
native call such as a pathological `string.find` pattern; only killing a
process does. An isolated context that times out is abandoned and refuses
further use. Use `ProcessRuntime` for plugins you do not control.
