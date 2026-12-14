//! Filesystem primitives shared by every operation.
//!
//! Everything here is synchronous and must run on a blocking thread.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Message used when cooperative cancellation aborts blocking work.
pub(crate) const CANCELLED: &str = "operation cancelled";

pub(crate) fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, CANCELLED)
}

/// Why a no-replace rename did not succeed.
///
/// Callers must distinguish these: treating "destination exists" as a generic
/// failure and falling back to a copy would silently destroy the existing item.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RenameError {
    #[error("destination already exists")]
    DestinationExists,
    #[error("source and destination are on different filesystems")]
    CrossDevice,
    #[error("{0}")]
    Io(io::Error),
}

impl RenameError {
    fn classify(error: io::Error) -> Self {
        if is_cross_device(&error) {
            Self::CrossDevice
        } else if error.kind() == io::ErrorKind::AlreadyExists {
            Self::DestinationExists
        } else {
            Self::Io(error)
        }
    }
}

impl From<RenameError> for io::Error {
    fn from(error: RenameError) -> Self {
        match error {
            RenameError::DestinationExists => {
                io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists")
            }
            RenameError::CrossDevice => io::Error::new(
                io::ErrorKind::CrossesDevices,
                "source and destination are on different filesystems",
            ),
            RenameError::Io(error) => error,
        }
    }
}

#[cfg(unix)]
fn is_cross_device(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EXDEV)
}

#[cfg(windows)]
fn is_cross_device(error: &io::Error) -> bool {
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    error.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE)
}

#[cfg(not(any(unix, windows)))]
fn is_cross_device(_error: &io::Error) -> bool {
    false
}

/// Rename `source` to `destination`, never replacing an existing destination.
///
/// Uses `renameat2(RENAME_NOREPLACE)` on Linux, `renamex_np(RENAME_EXCL)` on
/// Apple platforms and `MoveFileExW` without `REPLACE_EXISTING` on Windows.
/// Filesystems that reject the flag (NFS, SMB, exFAT, many FUSE mounts) fall
/// back to primitives that are still exclusive: `link` + `unlink` for files and
/// symlinks, `mkdir` + `rename` over the freshly created empty directory for
/// directories.
pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> Result<(), RenameError> {
    match platform::rename_noreplace(source, destination) {
        Some(result) => result.map_err(RenameError::classify),
        None => rename_noreplace_fallback(source, destination),
    }
}

fn rename_noreplace_fallback(source: &Path, destination: &Path) -> Result<(), RenameError> {
    let metadata = fs::symlink_metadata(source).map_err(RenameError::Io)?;
    if metadata.is_dir() {
        // `mkdir` is exclusive; POSIX `rename` atomically replaces the empty
        // directory it created, so no foreign content can be clobbered.
        fs::create_dir(destination).map_err(RenameError::classify)?;
        if let Err(error) = fs::rename(source, destination) {
            let _ = fs::remove_dir(destination);
            return Err(RenameError::classify(error));
        }
        return Ok(());
    }
    match fs::hard_link(source, destination) {
        Ok(()) => fs::remove_file(source).map_err(|error| {
            // Both names now refer to the data; report the stray source.
            RenameError::Io(io::Error::new(
                error.kind(),
                format!("renamed by linking, but the original name remains: {error}"),
            ))
        }),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(RenameError::DestinationExists)
        }
        Err(error) if is_cross_device(&error) => Err(RenameError::CrossDevice),
        // Filesystems without hard links (FAT, exFAT): a check-then-rename
        // is the best the platform offers.
        Err(_) => {
            if fs::symlink_metadata(destination).is_ok() {
                return Err(RenameError::DestinationExists);
            }
            fs::rename(source, destination).map_err(RenameError::classify)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
mod platform {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    /// `None` when the filesystem does not support an atomic no-replace rename.
    pub(super) fn rename_noreplace(source: &Path, destination: &Path) -> Option<io::Result<()>> {
        let (Ok(source), Ok(destination)) = (
            CString::new(source.as_os_str().as_bytes()),
            CString::new(destination.as_os_str().as_bytes()),
        ) else {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains a NUL byte",
            )));
        };
        // SAFETY: both C strings are NUL-terminated and outlive the call.
        let result = unsafe {
            // The system call itself: musl, which the static Linux build
            // uses, has no renameat2 wrapper. A kernel without the call
            // reports ENOSYS, which falls back below.
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    source.as_ptr(),
                    libc::AT_FDCWD,
                    destination.as_ptr(),
                    libc::RENAME_NOREPLACE,
                ) as libc::c_int
            }
            #[cfg(target_vendor = "apple")]
            {
                libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL)
            }
        };
        if result == 0 {
            return Some(Ok(()));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(code)
                if code == libc::ENOSYS
                    || code == libc::EINVAL
                    || code == libc::ENOTSUP
                    || code == libc::EOPNOTSUPP =>
            {
                None
            }
            _ => Some(Err(error)),
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    /// `path` as a NUL-terminated wide string. Like `std::fs`, a long absolute
    /// path takes the verbatim `\\?\` form so it can exceed `MAX_PATH`.
    pub(super) fn wide(path: &Path) -> Vec<u16> {
        use std::ffi::OsString;
        use std::path::{Component, Prefix};
        // The limit is 260 including the NUL; directories leave room for an
        // 8.3 name, hence std's 248.
        const LONG: usize = 248;
        let plain = || path.as_os_str().encode_wide().chain(Some(0)).collect();
        if path.as_os_str().len() < LONG || !path.is_absolute() {
            return plain();
        }
        // Verbatim paths are not normalised by Windows: build one from the
        // components, with backslashes, and leave `..` to the plain form.
        let mut verbatim = OsString::new();
        for component in path.components() {
            match component {
                Component::Prefix(prefix) => match prefix.kind() {
                    Prefix::Disk(drive) => {
                        verbatim.push(format!(r"\\?\{}:", char::from(drive)));
                    }
                    Prefix::UNC(server, share) => {
                        verbatim.push(r"\\?\UNC\");
                        verbatim.push(server);
                        verbatim.push(r"\");
                        verbatim.push(share);
                    }
                    Prefix::Verbatim(_)
                    | Prefix::VerbatimDisk(_)
                    | Prefix::VerbatimUNC(..)
                    | Prefix::DeviceNS(_) => return plain(),
                },
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    verbatim.push(r"\");
                    verbatim.push(name);
                }
                Component::ParentDir => return plain(),
            }
        }
        verbatim.encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn rename_noreplace(source: &Path, destination: &Path) -> Option<io::Result<()>> {
        let (source, destination) = (wide(source), wide(destination));
        // SAFETY: NUL-terminated UTF-16 buffers that outlive the call. Zero
        // flags exclude REPLACE_EXISTING and COPY_ALLOWED.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                0,
            )
        };
        Some(if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        })
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
mod platform {
    pub(super) fn rename_noreplace(
        _source: &std::path::Path,
        _destination: &std::path::Path,
    ) -> Option<std::io::Result<()>> {
        None
    }
}

/// Remove a file, symlink or directory tree without following symlinks.
///
/// A directory tree that is, or contains, a mount point is refused: removing
/// it would wipe the mounted volume, not just the user's directory.
pub(crate) fn remove_path(path: &Path) -> io::Result<()> {
    remove_path_with(path, false)
}

/// Like [`remove_path`], but directories that block their own removal for
/// lack of permission (mode `0o555`, `0o000`...) are made accessible first.
/// For trees the operation itself owns or has already copied elsewhere:
/// staging directories, the source of a completed cross-filesystem move, an
/// item the user chose to replace.
pub(crate) fn remove_path_forced(path: &Path) -> io::Result<()> {
    remove_path_with(path, true)
}

fn remove_path_with(path: &Path, force: bool) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            if let Some(mount) = find_mount_point(path, &metadata)? {
                return Err(io::Error::other(format!(
                    "'{}' is a mount point; not deleting across filesystems",
                    mount.display()
                )));
            }
            match fs::remove_dir_all(path) {
                Err(error) if force && error.kind() == io::ErrorKind::PermissionDenied => {
                    make_tree_accessible(path);
                    fs::remove_dir_all(path)
                }
                result => result,
            }
        }
        Ok(_) => remove_link_or_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The first directory at or beneath `root` that lies on another filesystem
/// than `root`'s parent. `root`'s own filesystem is judged against its parent,
/// so a mount point given as `root` is caught.
#[cfg(unix)]
fn find_mount_point(root: &Path, metadata: &fs::Metadata) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let Some(parent) = root.parent() else {
        return Ok(Some(root.to_path_buf()));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let outside = fs::metadata(parent)?.dev();
    if metadata.dev() != outside {
        return Ok(Some(root.to_path_buf()));
    }
    Ok(find_directory_where(root, |entry| entry.dev() != outside))
}

#[cfg(not(unix))]
fn find_mount_point(_root: &Path, _metadata: &fs::Metadata) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

#[cfg(unix)]
/// The first real (non-symlink) directory beneath `root` whose metadata
/// satisfies `matches`. Unreadable directories are skipped: removal reports
/// them.
fn find_directory_where(root: &Path, matches: impl Fn(&fs::Metadata) -> bool) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
                continue;
            }
            let path = entry.path();
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    if matches(&metadata) {
                        return Some(path);
                    }
                    pending.push(path);
                }
                _ => {}
            }
        }
    }
    None
}

/// Give the owner full access to every directory beneath (and including)
/// `root`, so the tree can be unlinked. Best effort; symlinks are not followed.
fn make_tree_accessible(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(metadata) = fs::symlink_metadata(&directory) else {
                continue;
            };
            if !metadata.is_dir() {
                continue;
            }
            let mode = metadata.permissions().mode();
            if mode & 0o700 != 0o700 {
                let _ = fs::set_permissions(&directory, fs::Permissions::from_mode(mode | 0o700));
            }
            if let Ok(entries) = fs::read_dir(&directory) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
}

fn remove_link_or_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

/// Recreate the symlink `source` (pointing at `target`) at `destination`.
pub(crate) fn symlink(target: &Path, source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let _ = source;
        std::os::unix::fs::symlink(target, destination)
    }
    #[cfg(windows)]
    {
        if fs::metadata(source).is_ok_and(|metadata| metadata.is_dir()) {
            std::os::windows::fs::symlink_dir(target, destination)
        } else {
            std::os::windows::fs::symlink_file(target, destination)
        }
    }
}

/// The modification time recorded in `metadata`, and its access time where the
/// platform records one. A missing access time is left untouched on the target
/// rather than failing the copy.
fn recorded_times(metadata: &fs::Metadata) -> io::Result<fs::FileTimes> {
    let times = fs::FileTimes::new().set_modified(metadata.modified()?);
    Ok(match metadata.accessed() {
        Ok(accessed) => times.set_accessed(accessed),
        Err(_) => times,
    })
}

/// Give `path` the access and modification times recorded in `metadata`.
pub(crate) fn set_times(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    fs::set_times(path, recorded_times(metadata)?)
}

/// Like [`set_times`], but sets the times of a symlink itself.
pub(crate) fn set_symlink_times(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    fs::set_times_nofollow(path, recorded_times(metadata)?)
}

/// A private directory beside its destination, removed on drop even when it
/// holds read-only directories.
pub(crate) struct Staging(Option<tempfile::TempDir>);

impl Staging {
    pub fn path(&self) -> &Path {
        self.0
            .as_ref()
            .map_or(Path::new(""), tempfile::TempDir::path)
    }

    /// Remove the directory and everything in it, reporting failure.
    pub fn close(mut self) -> io::Result<()> {
        match self.0.take() {
            Some(dir) => {
                remove_path_forced(dir.path())?;
                // Already unlinked above.
                match dir.close() {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                    result => result,
                }
            }
            None => Ok(()),
        }
    }

    /// Leave the directory on disk and return its path.
    pub fn keep(mut self) -> PathBuf {
        self.0
            .take()
            .map(tempfile::TempDir::keep)
            .unwrap_or_default()
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            // `TempDir` alone cannot unlink inside a `0o555` directory, which
            // would leak a full hidden copy.
            let _ = remove_path_forced(dir.path());
        }
    }
}

/// Reserve an owner-only directory beside `sibling`, on the same filesystem,
/// so its contents can later be published with a single rename.
pub(crate) fn staging_dir(sibling: &Path, prefix: &str) -> io::Result<Staging> {
    let parent = parent_or_current(sibling);
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent).map(|dir| Staging(Some(dir)))
}

/// Prefix of every staging directory this crate creates.
pub const STAGING_PREFIX: &str = ".gravityfile-";

pub(crate) fn parent_or_current(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Canonicalize the longest existing prefix of `path` and append the rest
/// lexically, so not-yet-created destinations can be compared with sources.
pub(crate) fn canonicalize_lenient(path: &Path) -> Option<PathBuf> {
    if let Ok(path) = dunce::canonicalize(path) {
        return Some(path);
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut suffix: Vec<OsString> = Vec::new();
    while let Some(name) = existing.file_name() {
        suffix.push(name.to_owned());
        existing = existing.parent()?;
        if let Ok(mut canonical) = dunce::canonicalize(existing) {
            canonical.extend(suffix.iter().rev());
            return Some(canonical);
        }
    }
    None
}

/// Whether `destination` equals or lies beneath the directory `source`,
/// resolving symlinked ancestors on both sides.
pub(crate) fn is_within_directory(source: &Path, destination: &Path) -> bool {
    if !fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir()) {
        return false;
    }
    match (
        canonicalize_lenient(source),
        canonicalize_lenient(destination),
    ) {
        (Some(source), Some(destination)) => destination.starts_with(source),
        _ => false,
    }
}

/// Whether two paths name the same filesystem object. A final symlink is
/// compared as itself, not as what it points to.
pub(crate) fn same_object(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Device and inode.
#[cfg(unix)]
fn file_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Volume serial number and file index, Windows' device and inode. Comparing
/// sizes and times instead would take two files written in the same clock
/// tick for one.
#[cfg(windows)]
fn file_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };
    // No access rights are needed to read the identity; backup semantics
    // allow opening directories, and the reparse flag keeps symlinks unfollowed.
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call and `info` is a valid
    // out-pointer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_path: &Path) -> io::Result<(u64, u64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file identity is not available on this platform",
    ))
}

/// True when a regular file still matches an earlier observation.
pub(crate) fn unchanged_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    let unchanged = after.is_file()
        && before.len() == after.len()
        && before.modified().ok() == after.modified().ok();
    #[cfg(unix)]
    let unchanged = {
        use std::os::unix::fs::MetadataExt;
        unchanged
            && before.ino() == after.ino()
            && before.dev() == after.dev()
            && before.ctime() == after.ctime()
            && before.ctime_nsec() == after.ctime_nsec()
    };
    unchanged
}

/// Resolve `path` component by component, following symlinks the way the
/// kernel would, and report whether the result stays inside `root`.
///
/// Unlike a lexical normalization this handles chained links such as
/// `a -> ..` followed by `b -> a/../..`. Missing trailing components are
/// resolved lexically. `root` must be canonical.
///
/// Leaving `root` even for a moment counts as escaping: `a -> ../root/x`
/// resolves back inside today, but names the directory it lives in, so it
/// points somewhere else once the tree is renamed (as staged extraction does
/// when it publishes).
pub(crate) fn resolves_within(root: &Path, path: &Path) -> io::Result<bool> {
    const MAX_LINKS: usize = 40;
    let mut resolved = PathBuf::new();
    let mut pending: Vec<OsString> = Vec::new();
    push_components(&mut pending, path, &mut resolved);
    let mut links = 0;
    while let Some(component) = pending.pop() {
        if component == ".." {
            if resolved == root {
                return Ok(false);
            }
            resolved.pop();
            continue;
        }
        let candidate = resolved.join(&component);
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(io::Error::other("too many levels of symbolic links"));
                }
                let target = fs::read_link(&candidate)?;
                push_components(&mut pending, &target, &mut resolved);
            }
            Ok(_) => resolved = candidate,
            Err(error) if error.kind() == io::ErrorKind::NotFound => resolved = candidate,
            Err(error) => return Err(error),
        }
    }
    Ok(resolved.starts_with(root))
}

/// Bytes available to an unprivileged user on the filesystem holding `path`.
#[cfg(unix)]
pub(crate) fn available_space(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: an all-zero `statvfs` is a valid out-value for the call below.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: NUL-terminated path and a valid out-pointer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(windows)]
pub(crate) fn available_space(path: &Path) -> io::Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide = platform::wide(path);
    let mut available = 0u64;
    // SAFETY: NUL-terminated UTF-16 path; the other out-pointers may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn available_space(_path: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "free space is not available on this platform",
    ))
}

/// Queue `path`'s components (reversed, for popping). Absolute paths reset
/// the resolution to their root.
fn push_components(pending: &mut Vec<OsString>, path: &Path, resolved: &mut PathBuf) {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                *resolved = PathBuf::from(component.as_os_str());
                parts.clear();
            }
            Component::CurDir => {}
            Component::ParentDir => parts.push(OsString::from("..")),
            Component::Normal(name) => parts.push(name.to_owned()),
        }
    }
    pending.extend(parts.into_iter().rev());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_noreplace_refuses_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(matches!(
            rename_noreplace(&a, &b),
            Err(RenameError::DestinationExists)
        ));
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        fs::remove_file(&b).unwrap();
        rename_noreplace(&a, &b).unwrap();
        assert_eq!(fs::read_to_string(&b).unwrap(), "a");
    }

    #[test]
    fn fallback_is_exclusive_for_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        let taken = dir.path().join("taken");
        fs::write(&file, "data").unwrap();
        fs::write(&taken, "keep").unwrap();
        assert!(matches!(
            rename_noreplace_fallback(&file, &taken),
            Err(RenameError::DestinationExists)
        ));
        rename_noreplace_fallback(&file, &dir.path().join("moved")).unwrap();
        assert!(!file.exists());

        let tree = dir.path().join("tree");
        fs::create_dir_all(tree.join("inner")).unwrap();
        let occupied = dir.path().join("occupied");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("keep"), "x").unwrap();
        assert!(rename_noreplace_fallback(&tree, &occupied).is_err());
        assert!(occupied.join("keep").exists());
        rename_noreplace_fallback(&tree, &dir.path().join("tree2")).unwrap();
        assert!(dir.path().join("tree2/inner").is_dir());
    }

    #[test]
    fn lenient_canonicalization_appends_missing_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        assert_eq!(
            canonicalize_lenient(&dir.path().join("missing/child")).unwrap(),
            root.join("missing/child")
        );
        assert!(is_within_directory(dir.path(), &dir.path().join("x/y")));
        assert!(!is_within_directory(&dir.path().join("x"), dir.path()));
    }

    #[cfg(unix)]
    #[test]
    fn chained_symlinks_are_resolved_like_the_kernel() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("root/d")).unwrap();
        let root = dunce::canonicalize(dir.path().join("root")).unwrap();
        std::os::unix::fs::symlink("..", root.join("d/l1")).unwrap();
        // Lexically `d/l1/../..` is `root`, but `l1` resolves to `root`, so
        // the kernel lands on root's parent.
        std::os::unix::fs::symlink("l1/../..", root.join("d/esc")).unwrap();
        assert!(resolves_within(&root, &root.join("d/l1")).unwrap());
        assert!(!resolves_within(&root, &root.join("d/esc")).unwrap());
        assert!(resolves_within(&root, &root.join("d/missing/file")).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leaves_the_root_and_returns_by_name_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap().join("payload");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("x"), "x").unwrap();
        std::os::unix::fs::symlink("../payload/x", root.join("a")).unwrap();
        std::os::unix::fs::symlink("../x", root.join("sub/ok")).unwrap();
        assert!(!resolves_within(&root, &root.join("a")).unwrap());
        assert!(resolves_within(&root, &root.join("sub/ok")).unwrap());
    }

    #[test]
    fn free_space_is_reported_for_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(available_space(dir.path()).unwrap() > 0);
        assert!(available_space(&dir.path().join("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn directory_search_finds_a_flagged_subdirectory_without_following_links() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        fs::create_dir_all(dir.path().join("elsewhere/deep")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), dir.path().join("a/link"))
            .unwrap();
        let wanted = fs::metadata(dir.path().join("a/b/c")).unwrap().ino();
        let found = find_directory_where(&dir.path().join("a"), |m| m.ino() == wanted);
        assert_eq!(found, Some(dir.path().join("a/b/c")));
        let deep = fs::metadata(dir.path().join("elsewhere/deep"))
            .unwrap()
            .ino();
        assert_eq!(
            find_directory_where(&dir.path().join("a"), |m| m.ino() == deep),
            None,
            "a symlinked directory must not be entered"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_ordinary_tree_is_not_a_mount_point() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("t/x/y")).unwrap();
        fs::write(dir.path().join("t/x/y/f"), "x").unwrap();
        remove_path(&dir.path().join("t")).unwrap();
        assert!(!dir.path().join("t").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_filesystem_root_is_refused() {
        let root = fs::symlink_metadata("/").unwrap();
        assert_eq!(
            find_mount_point(Path::new("/"), &root).unwrap(),
            Some(PathBuf::from("/"))
        );
        assert!(remove_path(Path::new("/")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn forced_removal_unlinks_read_only_trees_and_staging_drop_cleans_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = |path: &Path| {
            fs::create_dir_all(path.join("inner")).unwrap();
            fs::write(path.join("inner/file"), "x").unwrap();
            fs::set_permissions(path.join("inner"), fs::Permissions::from_mode(0o555)).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        };
        let tree = dir.path().join("tree");
        fs::create_dir(&tree).unwrap();
        locked(&tree);
        remove_path_forced(&tree).unwrap();
        assert!(!tree.exists());

        let staging = staging_dir(&dir.path().join("dest"), ".gravityfile-test-").unwrap();
        let staged = staging.path().to_path_buf();
        fs::create_dir(staged.join("payload")).unwrap();
        locked(&staged.join("payload"));
        drop(staging);
        assert!(!staged.exists(), "read-only staging must not leak");
    }
}
