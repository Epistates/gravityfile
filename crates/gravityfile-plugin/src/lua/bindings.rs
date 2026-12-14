//! Rust-to-Lua bindings for the gravityfile API.

use std::io::Read as _;

use mlua::{Lua, Table, Value as LuaValue};

use crate::sandbox::SandboxConfig;
use crate::types::{PluginError, PluginResult};

/// Whether the sandbox permits reading `path`, checking both the literal path
/// and its resolved form.
///
/// `can_read` alone is not enough for existence probes: a symlink inside an
/// allowed directory can point outside it, so the target is re-checked once the
/// path resolves. A path that does not resolve is judged on the literal form.
fn sandbox_allows_read(sandbox: Option<&SandboxConfig>, path: &std::path::Path) -> bool {
    let Some(sandbox) = sandbox else {
        return true;
    };
    if !sandbox.can_read(path) {
        return false;
    }
    match dunce::canonicalize(path) {
        Ok(resolved) => sandbox.can_read(&resolved),
        Err(_) => true,
    }
}

/// Open `real` for reading without ever blocking or following a final symlink.
///
/// Opening a FIFO for reading blocks until a writer appears, which would hang
/// the plugin forever (only killing the process ends it). `O_NONBLOCK` makes
/// the open return at once, and the file type is checked on the open handle,
/// so a path swapped for a FIFO or device after the check is still refused.
fn open_regular(real: &std::path::Path) -> mlua::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(real).map_err(mlua::Error::external)?;
    let metadata = file.metadata().map_err(mlua::Error::external)?;
    if !metadata.is_file() {
        return Err(mlua::Error::external(
            "Read denied: path is not a regular file",
        ));
    }
    Ok(file)
}

/// Check the sandbox and open the file. Returns the file and how many bytes
/// the plugin may read from it, or `None` when the path does not exist.
///
/// `requested_limit` is what the plugin asked for. A file larger than the
/// sandbox's `max_read_size` can still be read in part with a smaller limit;
/// asking for more than the sandbox allows from a file that large is refused
/// rather than silently cut.
fn open_readable_file(
    path: &std::path::Path,
    requested_limit: Option<usize>,
    sandbox: Option<&SandboxConfig>,
) -> mlua::Result<Option<(std::fs::File, usize)>> {
    if let Some(sb) = sandbox
        && !sb.can_read(path)
    {
        return Err(mlua::Error::external("Read denied by sandbox policy"));
    }

    let real = match dunce::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(mlua::Error::external(error)),
    };
    if let Some(sb) = sandbox
        && !sb.can_read(&real)
    {
        return Err(mlua::Error::external("Read denied by sandbox policy"));
    }

    let file = open_regular(&real)?;
    let length = file.metadata().map_err(mlua::Error::external)?.len();

    let limit = match sandbox {
        Some(sb) => {
            let wanted = requested_limit.unwrap_or(sb.max_read_size);
            if wanted > sb.max_read_size && length > sb.max_read_size as u64 {
                return Err(mlua::Error::external(format!(
                    "Read denied: file too large ({length} bytes > {} limit)",
                    sb.max_read_size
                )));
            }
            wanted.min(sb.max_read_size)
        }
        None => requested_limit.unwrap_or(1024 * 1024),
    };

    Ok(Some((file, limit)))
}

/// Read up to `limit` bytes of `file`, and whether the file had more.
fn read_limited(file: std::fs::File, limit: usize) -> mlua::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    // One byte past the limit tells whether the file was cut short.
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(mlua::Error::external)?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

/// Text for `bytes`: invalid UTF-8 becomes U+FFFD, except that a character the
/// read limit cut in half is dropped rather than turned into one.
fn lossy_text(mut bytes: Vec<u8>, truncated: bool) -> String {
    if truncated
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Create the 'fs' (filesystem) namespace.
pub fn create_fs_api(lua: &Lua, sandbox: Option<SandboxConfig>) -> PluginResult<Table> {
    let fs = lua.create_table().map_err(|e| PluginError::LoadError {
        name: "lua".into(),
        message: format!("Failed to create fs table: {}", e),
    })?;

    // fs.read(path, limit?) - Read up to `limit` bytes as text (invalid UTF-8 is replaced)
    let sb_clone1 = sandbox.clone();
    let read = lua
        .create_function(move |lua, (path, limit): (String, Option<usize>)| {
            let path = std::path::Path::new(&path);
            let Some((f, limit)) = open_readable_file(path, limit, sb_clone1.as_ref())? else {
                return Ok(LuaValue::Nil);
            };
            let (bytes, truncated) = read_limited(f, limit)?;
            let content = lossy_text(bytes, truncated);
            Ok(LuaValue::String(lua.create_string(content.as_str())?))
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("read", read).ok();

    // fs.read_bytes(path, limit?) - Read file as bytes
    let sb_clone2 = sandbox.clone();
    let read_bytes = lua
        .create_function(move |lua, (path, limit): (String, Option<usize>)| {
            let path = std::path::Path::new(&path);
            let Some((f, limit)) = open_readable_file(path, limit, sb_clone2.as_ref())? else {
                return Ok(LuaValue::Nil);
            };
            let (buf, _) = read_limited(f, limit)?;
            Ok(LuaValue::String(lua.create_string(&buf)?))
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("read_bytes", read_bytes).ok();

    // fs.exists(path) - Check if path exists
    let sb_clone3 = sandbox.clone();
    let exists = lua
        .create_function(move |_, path: String| {
            let path = std::path::Path::new(&path);
            if !sandbox_allows_read(sb_clone3.as_ref(), path) {
                return Ok(false); // Hide existence if not allowed to read
            }
            Ok(path.exists())
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("exists", exists).ok();

    // fs.is_dir(path) - Check if path is a directory
    let sb_clone4 = sandbox.clone();
    let is_dir = lua
        .create_function(move |_, path: String| {
            let path = std::path::Path::new(&path);
            if !sandbox_allows_read(sb_clone4.as_ref(), path) {
                return Ok(false);
            }
            Ok(path.is_dir())
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("is_dir", is_dir).ok();

    // fs.is_file(path) - Check if path is a file
    let sb_clone5 = sandbox.clone();
    let is_file = lua
        .create_function(move |_, path: String| {
            let path = std::path::Path::new(&path);
            if !sandbox_allows_read(sb_clone5.as_ref(), path) {
                return Ok(false);
            }
            Ok(path.is_file())
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("is_file", is_file).ok();

    // fs.metadata(path) - Get file metadata
    let sb_clone6 = sandbox.clone();
    let metadata = lua
        .create_function(move |lua, path: String| {
            let path = std::path::Path::new(&path);

            if !sandbox_allows_read(sb_clone6.as_ref(), path) {
                return Err(mlua::Error::external("Read denied by sandbox policy"));
            }

            let meta = match std::fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(LuaValue::Nil);
                }
                Err(error) => return Err(mlua::Error::external(error)),
            };

            let table = lua.create_table()?;
            table.set("size", meta.len())?;
            table.set("is_dir", meta.is_dir())?;
            table.set("is_file", meta.is_file())?;
            table.set("is_symlink", meta.is_symlink())?;
            table.set("readonly", meta.permissions().readonly())?;

            if let Ok(modified) = meta.modified()
                && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                table.set("modified", duration.as_secs())?;
            }

            if let Ok(created) = meta.created()
                && let Ok(duration) = created.duration_since(std::time::UNIX_EPOCH)
            {
                table.set("created", duration.as_secs())?;
            }

            Ok(LuaValue::Table(table))
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("metadata", metadata).ok();

    // fs.extension(path) - Get file extension
    let extension = lua
        .create_function(|lua, path: String| {
            let path = std::path::Path::new(&path);
            match path.extension().and_then(|e| e.to_str()) {
                Some(ext) => Ok(LuaValue::String(lua.create_string(ext)?)),
                None => Ok(LuaValue::Nil),
            }
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("extension", extension).ok();

    // fs.filename(path) - Get filename from path
    let filename = lua
        .create_function(|lua, path: String| {
            let path = std::path::Path::new(&path);
            match path.file_name().and_then(|n| n.to_str()) {
                Some(name) => Ok(LuaValue::String(lua.create_string(name)?)),
                None => Ok(LuaValue::Nil),
            }
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("filename", filename).ok();

    // fs.parent(path) - Get parent directory
    let parent = lua
        .create_function(|lua, path: String| {
            let path = std::path::Path::new(&path);
            match path.parent().and_then(|p| p.to_str()) {
                Some(parent) => Ok(LuaValue::String(lua.create_string(parent)?)),
                None => Ok(LuaValue::Nil),
            }
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("parent", parent).ok();

    // fs.join(path, ...) - Join path components
    let join = lua
        .create_function(|lua, paths: mlua::Variadic<String>| {
            let mut result = std::path::PathBuf::new();
            for p in paths {
                result.push(p);
            }
            Ok(LuaValue::String(
                lua.create_string(result.to_string_lossy().as_ref())?,
            ))
        })
        .map_err(|e| PluginError::LoadError {
            name: "lua".into(),
            message: e.to_string(),
        })?;
    fs.set("join", join).ok();

    Ok(fs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_reads_cannot_override_the_sandbox_size_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("large.txt");
        std::fs::write(&path, b"more than four bytes").unwrap();

        let mut sandbox = SandboxConfig::minimal().allow_read(temp.path());
        sandbox.max_read_size = 4;
        let lua = Lua::new();
        let fs = create_fs_api(&lua, Some(sandbox)).unwrap();
        lua.globals().set("fs", fs).unwrap();
        lua.globals()
            .set("path", path.to_string_lossy().as_ref())
            .unwrap();

        let error = lua
            .load("return fs.read(path, 1000000)")
            .eval::<String>()
            .unwrap_err();
        assert!(error.to_string().contains("file too large"));
    }

    #[cfg(unix)]
    #[test]
    fn lua_metadata_reports_symbolic_links_without_following_them() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target.txt");
        let link = temp.path().join("target-link");
        std::fs::write(&target, "target").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let sandbox = SandboxConfig::minimal().allow_read(temp.path());
        let lua = Lua::new();
        let fs = create_fs_api(&lua, Some(sandbox)).unwrap();
        lua.globals().set("fs", fs).unwrap();
        lua.globals()
            .set("path", link.to_string_lossy().as_ref())
            .unwrap();

        let is_symlink = lua
            .load("return fs.metadata(path).is_symlink")
            .eval::<bool>()
            .unwrap();
        assert!(is_symlink);
    }
}
