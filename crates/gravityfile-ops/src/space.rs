//! How much room a filesystem has.

use std::io;
use std::path::Path;

/// The size of the filesystem holding a path, and the room left on it for
/// this user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpace {
    /// Bytes the filesystem holds in all.
    pub total: u64,
    /// Bytes this user can still write: on Unix, without the blocks kept for
    /// the superuser.
    pub available: u64,
}

impl DiskSpace {
    /// The share of the filesystem in use, from 0.0 to 1.0.
    pub fn used_fraction(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            1.0 - (self.available.min(self.total) as f64 / self.total as f64)
        }
    }
}

/// The space on the filesystem that holds `path`.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> io::Result<DiskSpace> {
    let stats = rustix::fs::statvfs(path)?;
    let fragment = stats.f_frsize;
    Ok(DiskSpace {
        total: stats.f_blocks.saturating_mul(fragment),
        available: stats.f_bavail.saturating_mul(fragment),
    })
}

/// The space on the volume that holds `path`.
#[cfg(windows)]
pub fn disk_space(path: &Path) -> io::Result<DiskSpace> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated and the three outputs are valid u64s.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(DiskSpace { total, available })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filesystem_of_a_real_directory_has_a_size_and_room_within_it() {
        let dir = tempfile::tempdir().unwrap();
        let space = disk_space(dir.path()).unwrap();
        assert!(space.total > 0);
        assert!(space.available <= space.total);
        let used = space.used_fraction();
        assert!((0.0..=1.0).contains(&used), "{used}");
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(disk_space(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn the_used_fraction_is_clamped_and_safe_for_an_empty_filesystem() {
        let empty = DiskSpace {
            total: 0,
            available: 0,
        };
        assert_eq!(empty.used_fraction(), 0.0);
        let half = DiskSpace {
            total: 100,
            available: 50,
        };
        assert!((half.used_fraction() - 0.5).abs() < 1e-9);
        let odd = DiskSpace {
            total: 100,
            available: 200,
        };
        assert_eq!(odd.used_fraction(), 0.0);
    }
}
