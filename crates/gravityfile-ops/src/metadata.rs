//! Metadata a plain byte copy loses: extended attributes (Finder tags,
//! quarantine, SELinux labels), ACLs, BSD flags and birth times.
//!
//! These functions report failures instead of swallowing them: a move that
//! deletes its source after a copy must know the copy is not complete.

use std::fs;
use std::path::Path;

/// Copy extended attributes (and, on macOS, ACLs) from `source` to
/// `destination`, neither followed if it is a symlink. Returns a message for
/// every attribute that could not be copied. Filesystems without attribute
/// support and system-managed attributes this user may not set are not
/// failures.
pub(crate) fn copy_xattrs(source: &Path, destination: &Path) -> Vec<String> {
    platform::copy_xattrs(source, destination)
}

/// Copy what only the platform can: BSD flags and the creation time on macOS.
/// Nothing elsewhere. Call after the modification time is set, which can
/// otherwise move the creation time back.
pub(crate) fn copy_platform_metadata(source: &fs::Metadata, destination: &Path) -> Vec<String> {
    platform::copy_platform_metadata(source, destination)
}

/// Whether an error means the filesystem has no such feature.
#[cfg(unix)]
fn is_unsupported(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP
    )
}

/// Make `path` writable by its owner for the guard's lifetime. Setting an
/// attribute needs write permission, which a read-only file lacks.
#[cfg(unix)]
struct WritableGuard {
    path: std::path::PathBuf,
    original: Option<std::fs::Permissions>,
}

#[cfg(unix)]
impl WritableGuard {
    fn new(path: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let original = fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| !metadata.is_symlink() && metadata.permissions().mode() & 0o200 == 0)
            .map(|metadata| metadata.permissions());
        if let Some(original) = &original {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(original.mode() | 0o200));
        }
        Self {
            path: path.to_path_buf(),
            original,
        }
    }
}

#[cfg(unix)]
impl Drop for WritableGuard {
    fn drop(&mut self) {
        if let Some(original) = self.original.take() {
            let _ = fs::set_permissions(&self.path, original);
        }
    }
}

#[cfg(all(unix, not(target_vendor = "apple")))]
mod platform {
    use std::fs;
    use std::path::Path;

    use super::{WritableGuard, is_unsupported};

    pub(super) fn copy_xattrs(source: &Path, destination: &Path) -> Vec<String> {
        let names = match xattr::list(source) {
            Ok(names) => names.collect::<Vec<_>>(),
            Err(error) if is_unsupported(&error) => return Vec::new(),
            Err(error) => return vec![format!("cannot list extended attributes: {error}")],
        };
        if names.is_empty() {
            return Vec::new();
        }
        let _writable = WritableGuard::new(destination);
        let mut failures = Vec::new();
        for name in names {
            let value = match xattr::get(source, &name) {
                Ok(Some(value)) => value,
                // Removed while copying.
                Ok(None) => continue,
                Err(error) if is_unsupported(&error) => continue,
                Err(error) => {
                    failures.push(format!("cannot read extended attribute {name:?}: {error}"));
                    continue;
                }
            };
            if let Err(error) = xattr::set(destination, &name, &value) {
                if is_unsupported(&error) || is_privileged_denial(&name, &error) {
                    tracing::debug!(path = %destination.display(), ?name, %error, "xattr not copied");
                } else {
                    failures.push(format!("cannot copy extended attribute {name:?}: {error}"));
                }
            }
        }
        failures
    }

    /// `security.*`, `trusted.*` and `system.*` attributes need privileges an
    /// ordinary user lacks; only `user.*` carries user data.
    fn is_privileged_denial(name: &std::ffi::OsStr, error: &std::io::Error) -> bool {
        let denied = matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EPERM || code == libc::EACCES
        );
        denied && !name.as_encoded_bytes().starts_with(b"user.")
    }

    pub(super) fn copy_platform_metadata(
        _source: &fs::Metadata,
        _destination: &Path,
    ) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(target_vendor = "apple")]
mod platform {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::{WritableGuard, is_unsupported};

    unsafe extern "C" {
        /// `copyfile(3)`: declared here because the `libc` crate has the
        /// flags but not the function.
        fn copyfile(
            from: *const c_char,
            to: *const c_char,
            state: *mut c_void,
            flags: u32,
        ) -> c_int;
    }

    fn c_path(path: &Path) -> Result<CString, String> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| "path contains a NUL byte".into())
    }

    /// Extended attributes, resource forks and ACLs through `copyfile(3)`,
    /// which knows which attributes the system manages itself.
    pub(super) fn copy_xattrs(source: &Path, destination: &Path) -> Vec<String> {
        let (from, to) = match (c_path(source), c_path(destination)) {
            (Ok(from), Ok(to)) => (from, to),
            (Err(error), _) | (_, Err(error)) => return vec![error],
        };
        let _writable = WritableGuard::new(destination);
        let flags = libc::COPYFILE_ACL | libc::COPYFILE_XATTR | libc::COPYFILE_NOFOLLOW;
        // SAFETY: both strings are NUL-terminated and outlive the call; a null
        // state asks for a temporary one.
        let result = unsafe { copyfile(from.as_ptr(), to.as_ptr(), std::ptr::null_mut(), flags) };
        if result == 0 {
            return Vec::new();
        }
        let error = std::io::Error::last_os_error();
        if is_unsupported(&error) {
            Vec::new()
        } else {
            vec![format!("cannot copy extended attributes and ACLs: {error}")]
        }
    }

    pub(super) fn copy_platform_metadata(source: &fs::Metadata, destination: &Path) -> Vec<String> {
        let mut failures = Vec::new();
        let to = match c_path(destination) {
            Ok(to) => to,
            Err(error) => return vec![error],
        };
        if let Ok(created) = source.created()
            && let Err(error) = set_birth_time(&to, created)
        {
            failures.push(format!("cannot copy the creation time: {error}"));
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt;
            // The user flags that describe the file, not those that lock it:
            // an immutable copy could neither be renamed into place nor
            // cleaned up.
            let flags = source.st_flags() & (libc::UF_NODUMP | libc::UF_HIDDEN);
            // SAFETY: NUL-terminated path; `lchflags` does not follow links.
            if flags != 0 && unsafe { libc::lchflags(to.as_ptr(), flags) } != 0 {
                let error = std::io::Error::last_os_error();
                if !is_unsupported(&error) {
                    failures.push(format!("cannot copy file flags: {error}"));
                }
            }
        }
        failures
    }

    pub(super) fn set_birth_time(
        path: &CString,
        created: std::time::SystemTime,
    ) -> std::io::Result<()> {
        let since_epoch = created
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)?;
        let mut time = libc::timespec {
            tv_sec: since_epoch.as_secs() as libc::time_t,
            tv_nsec: since_epoch.subsec_nanos() as _,
        };
        let mut attributes = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_CRTIME,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        // SAFETY: NUL-terminated path; `attributes` and `time` are valid for
        // the sizes passed and live across the call.
        let result = unsafe {
            libc::setattrlist(
                path.as_ptr(),
                (&raw mut attributes).cast(),
                (&raw mut time).cast(),
                std::mem::size_of::<libc::timespec>(),
                libc::FSOPT_NOFOLLOW,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            // Volumes without creation times (FAT variants) simply lack the
            // attribute.
            if is_unsupported(&error) || error.raw_os_error() == Some(libc::EINVAL) {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

#[cfg(not(unix))]
mod platform {
    use std::fs;
    use std::path::Path;

    pub(super) fn copy_xattrs(_source: &Path, _destination: &Path) -> Vec<String> {
        Vec::new()
    }

    pub(super) fn copy_platform_metadata(
        _source: &fs::Metadata,
        _destination: &Path,
    ) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn supports_user_xattrs(dir: &Path) -> bool {
        let probe = dir.join("probe");
        fs::write(&probe, "").unwrap();
        xattr::set(&probe, "user.gravityfile.probe", b"1").is_ok()
    }

    #[cfg(unix)]
    #[test]
    fn user_attributes_are_copied_even_to_read_only_files_and_symlinks_are_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        if !supports_user_xattrs(dir.path()) {
            return;
        }
        let (source, destination) = (dir.path().join("source"), dir.path().join("destination"));
        fs::write(&source, "x").unwrap();
        fs::write(&destination, "x").unwrap();
        xattr::set(&source, "user.gravityfile.tag", b"blue").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o444)).unwrap();

        assert_eq!(copy_xattrs(&source, &destination), Vec::<String>::new());
        assert_eq!(
            xattr::get(&destination, "user.gravityfile.tag").unwrap(),
            Some(b"blue".to_vec())
        );
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o444,
            "the guard must restore the mode"
        );
    }

    // `copyfile(3)` creates a missing destination instead of failing.
    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn a_failing_attribute_is_reported_not_swallowed() {
        let dir = tempfile::tempdir().unwrap();
        if !supports_user_xattrs(dir.path()) {
            return;
        }
        let source = dir.path().join("source");
        fs::write(&source, "x").unwrap();
        xattr::set(&source, "user.gravityfile.tag", b"blue").unwrap();
        // The destination does not exist: setting an attribute must fail loudly.
        let failures = copy_xattrs(&source, &dir.path().join("missing"));
        assert_eq!(failures.len(), 1, "{failures:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_acls_flags_and_creation_time_are_copied() {
        use std::os::unix::ffi::OsStrExt;
        use std::process::Command;
        use std::time::{Duration, UNIX_EPOCH};
        let dir = tempfile::tempdir().unwrap();
        let (source, destination) = (dir.path().join("source"), dir.path().join("destination"));
        fs::write(&source, "x").unwrap();
        fs::write(&destination, "x").unwrap();
        let run = |program: &str, args: &[&std::ffi::OsStr]| {
            let output = Command::new(program).args(args).output().unwrap();
            assert!(output.status.success(), "{program}: {output:?}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let os = |text: &'static str| std::ffi::OsStr::new(text);
        run(
            "/bin/chmod",
            &[os("+a"), os("everyone deny delete"), source.as_os_str()],
        );
        run("/usr/bin/chflags", &[os("hidden"), source.as_os_str()]);
        let created = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let c_source = std::ffi::CString::new(source.as_os_str().as_bytes()).unwrap();
        platform::set_birth_time(&c_source, created).unwrap();

        assert_eq!(copy_xattrs(&source, &destination), Vec::<String>::new());
        let metadata = fs::symlink_metadata(&source).unwrap();
        assert_eq!(
            copy_platform_metadata(&metadata, &destination),
            Vec::<String>::new()
        );

        let acl = run("/bin/ls", &[os("-le"), destination.as_os_str()]);
        assert!(acl.contains("deny delete"), "{acl}");
        let flags = run("/bin/ls", &[os("-lO"), destination.as_os_str()]);
        assert!(flags.contains("hidden"), "{flags}");
        assert_eq!(
            fs::metadata(&destination).unwrap().created().unwrap(),
            created
        );
        run(
            "/bin/chmod",
            &[os("-N"), source.as_os_str(), destination.as_os_str()],
        );
    }
}
