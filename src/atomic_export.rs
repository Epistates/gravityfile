//! Private export staging: the file is created readable by its owner alone and
//! takes the permissions of the file it replaces only when it is published. Unix operations remain relative to one open parent.
//! This does not protect against writers who can replace entries inside that
//! directory, nor constrain ancestor resolution when the parent is first opened.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
pub(crate) struct StagedExport {
    file: File,
    parent: File,
    staging_name: Option<std::ffi::OsString>,
    output_name: std::ffi::OsString,
}

#[cfg(unix)]
impl StagedExport {
    pub(crate) fn new(path: &Path) -> io::Result<Self> {
        use rustix::fs::{Mode, OFlags, open, openat};
        use std::os::unix::ffi::OsStrExt;

        // Path::file_name normalizes trailing separators and `.`; do not turn
        // an invalid directory destination into replacement of a regular file.
        let tail = path.as_os_str().as_bytes().rsplit(|b| *b == b'/').next();
        if matches!(tail, None | Some(b"" | b"." | b"..")) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "export destination must name a file",
            ));
        }
        let output_name = path
            .file_name()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "export destination must name a file",
                )
            })?
            .to_owned();
        let parent_path = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = File::from(open(
            parent_path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        for _ in 0..128 {
            let mut nonce = [0_u8; 16];
            getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
            let name = format!(".gravityfile-export-{:032x}", u128::from_ne_bytes(nonce));
            match openat(
                &parent,
                name.as_str(),
                OFlags::WRONLY
                    | OFlags::CREATE
                    | OFlags::EXCL
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => {
                    return Ok(Self {
                        file: File::from(fd),
                        parent,
                        staging_name: Some(name.into()),
                        output_name,
                    });
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique export staging file",
        ))
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub(crate) fn persist(&mut self) -> io::Result<()> {
        let name = self
            .staging_name
            .as_ref()
            .ok_or_else(|| io::Error::other("export already published"))?;
        self.inherit_permissions()?;
        rustix::fs::renameat(&self.parent, name, &self.parent, &self.output_name)?;
        self.staging_name = None;
        Ok(())
    }

    /// Give the staged file the permission bits of the regular file it is about
    /// to replace, so that re-exporting to a shared file keeps it shared. A new
    /// file, or a replaced symlink or special file, stays private.
    fn inherit_permissions(&self) -> io::Result<()> {
        use rustix::fs::{AtFlags, FileType, Mode, fchmod, statat};
        match statat(&self.parent, &self.output_name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(previous) if FileType::from_raw_mode(previous.st_mode) == FileType::RegularFile => {
                // Setuid, setgid and sticky bits are not carried over.
                fchmod(&self.file, Mode::from_raw_mode(previous.st_mode & 0o777))?;
            }
            Ok(_) | Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    pub(crate) fn sync_parent(&self) -> io::Result<()> {
        self.parent.sync_all()
    }
}

#[cfg(unix)]
impl Drop for StagedExport {
    fn drop(&mut self) {
        if let Some(name) = &self.staging_name {
            let _ = rustix::fs::unlinkat(&self.parent, name, rustix::fs::AtFlags::empty());
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct StagedExport {
    file: File,
    staging: Option<tempfile::TempPath>,
    output: std::path::PathBuf,
}

#[cfg(not(unix))]
impl StagedExport {
    pub(crate) fn new(path: &Path) -> io::Result<Self> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let (file, staging) = tempfile::NamedTempFile::new_in(parent)?.into_parts();
        Ok(Self {
            file,
            staging: Some(staging),
            output: path.to_owned(),
        })
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub(crate) fn persist(&mut self) -> io::Result<()> {
        let staging = self
            .staging
            .take()
            .ok_or_else(|| io::Error::other("export already published"))?;
        staging.persist(&self.output).map_err(|e| e.error)
    }

    pub(crate) fn sync_parent(&self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    fn publish(path: &Path) {
        let mut staged = StagedExport::new(path).unwrap();
        // Until it is published the file stays private, whatever it replaces.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|entry| entry.to_string_lossy().contains(".gravityfile-export-"))
                .map(|entry| mode(&entry))
                .collect::<Vec<_>>(),
            [0o600]
        );
        staged.file_mut().write_all(b"new").unwrap();
        staged.persist().unwrap();
    }

    #[test]
    fn new_exports_are_private() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("export.json");
        publish(&path);
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        let directory = tempfile::tempdir().unwrap();
        for old in [0o644, 0o664, 0o640, 0o400, 0o755] {
            let path = directory.path().join(format!("export-{old:o}.json"));
            std::fs::write(&path, b"old").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(old)).unwrap();
            publish(&path);
            assert_eq!(mode(&path), old, "{old:o}");
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
        }
    }

    #[test]
    fn special_bits_and_symlink_targets_are_not_inherited() {
        let directory = tempfile::tempdir().unwrap();
        let sticky = directory.path().join("sticky.json");
        std::fs::write(&sticky, b"old").unwrap();
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o4755)).unwrap();
        publish(&sticky);
        assert_eq!(mode(&sticky), 0o755);

        let target = directory.path().join("target.json");
        std::fs::write(&target, b"target").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666)).unwrap();
        let link = directory.path().join("link.json");
        symlink(&target, &link).unwrap();
        publish(&link);
        assert_eq!(mode(&link), 0o600);
        assert!(!std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"target");
        assert_eq!(mode(&target), 0o666);
    }
}
