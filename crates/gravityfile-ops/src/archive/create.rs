//! Archive creation.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use tokio_util::sync::CancellationToken;

use super::{ArchiveError, ArchiveFormat, ArchiveResult, check_cancel};
use crate::fs::{
    RenameError, canonicalize_lenient, is_within_directory, rename_noreplace, staging_dir,
};

/// Create an archive at `archive_path` from files and directories.
///
/// Directories are added recursively; symlinks are stored as links. The
/// archive is written to private staging and published only when complete, so
/// a failure never leaves a corrupt archive behind. On Unix the archive is
/// owner-only (`0600`) because it can aggregate private files.
///
/// # Errors
///
/// [`ArchiveError::DestinationExists`] if `archive_path` exists; I/O errors
/// for unreadable sources or an unwritable destination.
///
/// # Example
///
/// ```no_run
/// use std::path::PathBuf;
/// use gravityfile_ops::{create_archive, ArchiveFormat};
///
/// create_archive(
///     &[PathBuf::from("src/"), PathBuf::from("Cargo.toml")],
///     &PathBuf::from("backup.tar.zst"),
///     ArchiveFormat::TarZst,
/// )?;
/// # Ok::<(), gravityfile_ops::ArchiveError>(())
/// ```
pub fn create_archive(
    files: &[PathBuf],
    archive_path: &Path,
    format: ArchiveFormat,
) -> ArchiveResult<()> {
    create_archive_cancellable(files, archive_path, format, &CancellationToken::new())
}

/// [`create_archive`] with cooperative cancellation up to publication.
pub fn create_archive_cancellable(
    files: &[PathBuf],
    archive_path: &Path,
    format: ArchiveFormat,
    cancel: &CancellationToken,
) -> ArchiveResult<()> {
    check_cancel(cancel)?;
    if std::fs::symlink_metadata(archive_path).is_ok() {
        return Err(ArchiveError::DestinationExists(archive_path.to_path_buf()));
    }
    let invalid = |message: String| {
        ArchiveError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            message,
        ))
    };
    let mut names = std::collections::HashSet::new();
    for source in files {
        check_cancel(cancel)?;
        let name = source.file_name().ok_or_else(|| {
            invalid(format!(
                "Archive source '{}' has no filename",
                source.display()
            ))
        })?;
        if !names.insert(name.to_os_string()) {
            return Err(invalid(format!(
                "Archive sources share the entry name '{}'",
                name.to_string_lossy()
            )));
        }
        let same_path = matches!(
            (canonicalize_lenient(source), canonicalize_lenient(archive_path)),
            (Some(source), Some(destination)) if source == destination
        );
        if same_path || is_within_directory(source, archive_path) {
            return Err(invalid(format!(
                "Archive destination '{}' cannot be inside source '{}'",
                archive_path.display(),
                source.display()
            )));
        }
    }

    let staging = staging_dir(archive_path, ".gravityfile-archive-")?;
    let staged_path = staging.path().join("payload");
    let file = create_archive_file(&staged_path, cancel)?;
    let result = match format {
        ArchiveFormat::Zip => create_zip(files, file, cancel),
        ArchiveFormat::Tar => create_tar_to_writer(files, file),
        compressed => create_compressed_tar(files, file, compressed),
    };
    let output = match result {
        Ok(output) => output,
        Err(_) if cancel.is_cancelled() => return Err(ArchiveError::Cancelled),
        Err(error) => return Err(error),
    };
    check_cancel(cancel)?;
    // Flush what is buffered and make it durable before it is published; a
    // failure here must not be lost to a silent drop.
    output.finish()?;
    rename_noreplace(&staged_path, archive_path).map_err(|error| match error {
        RenameError::DestinationExists => {
            ArchiveError::DestinationExists(archive_path.to_path_buf())
        }
        other => ArchiveError::Io(other.into()),
    })?;
    if let Err(error) = staging.close() {
        tracing::warn!(%error, "archive published; staging cleanup incomplete");
    }
    Ok(())
}

/// Archive file writes are many and small (tar headers, zip records); buffer
/// them rather than paying a system call each.
const OUTPUT_BUFFER_BYTES: usize = 256 * 1024;

pub(super) struct ArchiveOutput {
    file: BufWriter<File>,
    cancel: CancellationToken,
}
impl ArchiveOutput {
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.is_cancelled() {
            // Interrupted would make some copy loops retry indefinitely.
            Err(std::io::Error::other("archive creation cancelled"))
        } else {
            Ok(())
        }
    }

    /// Write out the buffer and sync the file to disk, reporting any failure.
    pub(super) fn finish(mut self) -> std::io::Result<()> {
        self.flush()?;
        self.file.get_ref().sync_all()
    }
}
impl Write for ArchiveOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        self.file.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.check()?;
        self.file.flush()
    }
}
impl std::io::Seek for ArchiveOutput {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.check()?;
        std::io::Seek::seek(&mut self.file, position)
    }
}

// Archives can aggregate private files. Keep the container owner-only after
// it leaves private staging; entry permissions do not protect compressed bytes.
pub(super) fn create_archive_file(
    path: &Path,
    cancel: &CancellationToken,
) -> std::io::Result<ArchiveOutput> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(ArchiveOutput {
        file: BufWriter::with_capacity(OUTPUT_BUFFER_BYTES, options.open(path)?),
        cancel: cancel.clone(),
    })
}

fn create_zip(
    files: &[PathBuf],
    file: ArchiveOutput,
    cancel: &CancellationToken,
) -> ArchiveResult<ArchiveOutput> {
    let mut archive = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for path in files {
        // MED-5: return error when file_name() is None
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_owned(),
            None => {
                return Err(ArchiveError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Path '{}' has no filename component", path.display()),
                )));
            }
        };
        add_path_to_zip(&mut archive, path, &name, &options, cancel, true)?;
    }

    Ok(archive.finish()?)
}

/// Recursively add a path to a ZIP archive.
///
/// Handles regular files, directories, and symlinks.
/// Uses a visited set to detect and prevent symlink loops.
fn add_path_to_zip<W: Write + std::io::Seek>(
    archive: &mut zip::ZipWriter<W>,
    path: &Path,
    name: &str,
    options: &zip::write::SimpleFileOptions,
    cancel: &CancellationToken,
    top_level: bool,
) -> ArchiveResult<()> {
    add_path_to_zip_with_visited(
        archive,
        path,
        name,
        options,
        &mut std::collections::HashSet::new(),
        cancel,
        top_level,
    )
}

/// `options` carrying the modification time recorded in `metadata`: the
/// extended timestamp field (exact, UTC; what extractors use) and the DOS
/// date, which has no time zone and is written as UTC.
fn with_modified_time(
    options: &zip::write::SimpleFileOptions,
    metadata: &std::fs::Metadata,
) -> zip::write::FullFileOptions<'static, 'static> {
    let plain = (*options).into_full_options();
    let Some(seconds) = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs())
    else {
        return plain;
    };
    let mut full = plain.clone();
    // Times beyond 2106 do not fit the field; the entry keeps none.
    if let Some(seconds) = u32::try_from(seconds).ok()
        && let Ok(with_field) = (*options).with_extended_timestamp(Some(seconds), None, None)
    {
        full = with_field;
    }
    let (year, month, day, hour, minute, second) = civil_from_unix(seconds);
    match zip::DateTime::from_date_and_time(year, month, day, hour, minute, second) {
        Ok(date_time) => full.last_modified_time(date_time),
        Err(_) => full,
    }
}

/// UTC calendar fields of a Unix time (days-from-civil inverse).
fn civil_from_unix(seconds: u64) -> (u16, u8, u8, u8, u8, u8) {
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        year.clamp(0, i64::from(u16::MAX)) as u16,
        month as u8,
        day as u8,
        (remainder / 3_600) as u8,
        (remainder % 3_600 / 60) as u8,
        (remainder % 60) as u8,
    )
}

pub(super) fn zip_utf8(value: &std::ffi::OsStr) -> ArchiveResult<&str> {
    value.to_str().ok_or_else(|| {
        ArchiveError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ZIP names and symlink targets must be UTF-8; use TAR for native path bytes",
        ))
    })
}

/// Internal implementation with visited tracking for loop detection.
fn add_path_to_zip_with_visited<W: Write + std::io::Seek>(
    archive: &mut zip::ZipWriter<W>,
    path: &Path,
    name: &str,
    options: &zip::write::SimpleFileOptions,
    visited: &mut std::collections::HashSet<PathBuf>,
    cancel: &CancellationToken,
    top_level: bool,
) -> ArchiveResult<()> {
    check_cancel(cancel)?;
    // Use symlink_metadata to detect symlinks without following them
    let metadata = std::fs::symlink_metadata(path)?;
    let entry_options = with_modified_time(options, &metadata);

    if metadata.is_symlink() {
        // Handle symlink
        let target = std::fs::read_link(path)?;

        let target = zip_utf8(target.as_os_str())?;
        archive.add_symlink(name, target, entry_options)?;
    } else if metadata.is_dir() {
        // Detect symlink loops by checking canonical path
        let canonical = match dunce::canonicalize(path) {
            Ok(c) => c,
            Err(_) => path.to_path_buf(),
        };

        if !visited.insert(canonical.clone()) {
            // Already visited this directory (symlink loop)
            // LOW-3: use tracing::warn! instead of eprintln!
            tracing::warn!("Skipping symlink loop at {}", path.display());
            return Ok(());
        }

        // Add directory entry
        let dir_name = if name.ends_with('/') {
            name.to_string()
        } else {
            format!("{}/", name)
        };
        archive.add_directory(&dir_name, entry_options)?;

        // Recursively add contents
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let entry_path = entry.path();
            let filename = entry.file_name();
            let filename = zip_utf8(&filename)?;
            let entry_name = format!("{}{}", dir_name, filename);
            add_path_to_zip_with_visited(
                archive,
                &entry_path,
                &entry_name,
                options,
                visited,
                cancel,
                false,
            )?;
        }

        // Remove from visited when done with this branch
        visited.remove(&canonical);
    } else if metadata.is_file() {
        // ZIP64 must be declared up front for entries of 4 GiB or more.
        let file_options = entry_options.large_file(metadata.len() >= u64::from(u32::MAX));
        #[cfg(unix)]
        let file_options = {
            use std::os::unix::fs::PermissionsExt;
            file_options.unix_permissions(metadata.permissions().mode() & 0o777)
        };
        archive.start_file(name, file_options)?;
        let mut file = open_zip_source(path, &metadata)?;
        copy_zip_source(&mut file, &metadata, archive)?;
    } else if top_level {
        return Err(unsupported_file_type(path));
    } else {
        // A socket, FIFO or device inside a tree carries no data and cannot be
        // extracted; leave it out rather than fail the whole archive.
        tracing::warn!("Skipping special file {}", path.display());
    }

    Ok(())
}

fn unsupported_file_type(path: &Path) -> ArchiveError {
    ArchiveError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("Unsupported file type: {}", path.display()),
    ))
}

pub(super) fn copy_zip_source(
    file: &mut File,
    inspected: &std::fs::Metadata,
    writer: &mut impl Write,
) -> std::io::Result<()> {
    if !crate::fs::unchanged_file(inspected, &file.metadata()?) {
        return Err(std::io::Error::other("ZIP source changed before reading"));
    }
    // Never chase a growing file. No bytes beyond the inspected length may
    // enter the staged archive, even if the writer appends concurrently.
    let copied = std::io::copy(&mut (&mut *file).take(inspected.len()), writer)?;
    if copied != inspected.len() || !crate::fs::unchanged_file(inspected, &file.metadata()?) {
        return Err(std::io::Error::other("ZIP source changed while reading"));
    }
    Ok(())
}

pub(super) fn open_zip_source(path: &Path, inspected: &std::fs::Metadata) -> std::io::Result<File> {
    open_source(path, inspected, "ZIP")
}

/// Open the regular file `inspected` described, refusing a replacement that
/// appeared since; `kind` names the archive format in errors.
fn open_source(path: &Path, inspected: &std::fs::Metadata, kind: &str) -> std::io::Result<File> {
    if !inspected.is_file() {
        return Err(std::io::Error::other(format!(
            "{kind} source is not a regular file"
        )));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(std::io::Error::other(format!(
            "{kind} source changed type while opening"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if inspected.dev() != opened.dev() || inspected.ino() != opened.ino() {
            return Err(std::io::Error::other(format!(
                "{kind} source was replaced while opening"
            )));
        }
    }
    Ok(file)
}

pub(super) fn create_compressed_tar<W: Write>(
    files: &[PathBuf],
    writer: W,
    format: ArchiveFormat,
) -> ArchiveResult<W> {
    // TAR completion does not finish its compression writer. Explicitly finish
    // both layers so trailer/flush failures cannot be discarded by Drop.
    Ok(match format {
        ArchiveFormat::TarGz => create_tar_to_writer(
            files,
            flate2::write::GzEncoder::new(writer, flate2::Compression::default()),
        )?
        .finish()?,
        ArchiveFormat::TarBz2 => create_tar_to_writer(
            files,
            bzip2::write::BzEncoder::new(writer, bzip2::Compression::default()),
        )?
        .finish()?,
        ArchiveFormat::TarXz => {
            create_tar_to_writer(files, xz2::write::XzEncoder::new(writer, 6))?.finish()?
        }
        ArchiveFormat::TarZst => {
            let mut encoder = zstd::stream::write::Encoder::new(writer, 3)?;
            encoder
                .multithread(std::thread::available_parallelism().map_or(1, |n| n.get() as u32))?;
            create_tar_to_writer(files, encoder)?.finish()?
        }
        ArchiveFormat::Zip | ArchiveFormat::Tar => {
            return Err(ArchiveError::UnsupportedFormat(format.extension().into()));
        }
    })
}

/// Create a TAR archive to a writer.
///
/// Handles regular files, directories, and symlinks (stored as links). The
/// tree is walked here, not by `tar::Builder::append_dir_all`, because that
/// copies whatever a file holds when it gets there: a file that grows or
/// shrinks mid-archive makes its header disagree with its data and
/// misaligns every later entry. Sources are read the way ZIP creation reads
/// them: a bounded length, checked for change before and after.
///
/// Sockets, FIFOs and devices inside a tree are skipped (they carry no data
/// and cannot be extracted); naming one as a source is an error.
pub(super) fn create_tar_to_writer<W: Write>(files: &[PathBuf], writer: W) -> ArchiveResult<W> {
    let mut archive = tar::Builder::new(writer);
    archive.follow_symlinks(false); // Store symlinks as symlinks, not as their targets

    for path in files {
        // TAR represents native Unix path bytes; do not route its top-level
        // names through ZIP's UTF-8-only name handling.
        let name = match path.file_name() {
            Some(n) => Path::new(n),
            None => {
                return Err(ArchiveError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Path '{}' has no filename component", path.display()),
                )));
            }
        };
        append_tree(&mut archive, path, name)?;
    }

    Ok(archive.into_inner()?)
}

/// Add `root` and everything beneath it, depth first with sorted siblings so
/// the same tree always produces the same archive.
fn append_tree<W: Write>(
    archive: &mut tar::Builder<W>,
    root: &Path,
    name: &Path,
) -> ArchiveResult<()> {
    let mut pending = vec![(root.to_path_buf(), name.to_path_buf())];
    while let Some((path, entry_name)) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path)?;
        let file_type = metadata.file_type();
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&metadata, tar::HeaderMode::Complete);
        if file_type.is_symlink() {
            let target = std::fs::read_link(&path)?;
            header.set_size(0);
            archive.append_link(&mut header, &entry_name, &target)?;
        } else if file_type.is_dir() {
            header.set_size(0);
            archive.append_data(&mut header, &entry_name, std::io::empty())?;
            let mut children = Vec::new();
            for child in std::fs::read_dir(&path)? {
                children.push(child?.file_name());
            }
            children.sort();
            // Popped last-in-first-out: push in reverse to visit in order.
            pending.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|child| (path.join(&child), entry_name.join(&child))),
            );
        } else if file_type.is_file() {
            append_file(archive, &mut header, &path, &entry_name, &metadata)?;
        } else if path == root {
            return Err(unsupported_file_type(&path));
        } else {
            tracing::warn!("Skipping special file {}", path.display());
        }
    }
    Ok(())
}

/// Append a regular file, writing exactly the length its header declares.
fn append_file<W: Write>(
    archive: &mut tar::Builder<W>,
    header: &mut tar::Header,
    path: &Path,
    entry_name: &Path,
    inspected: &std::fs::Metadata,
) -> ArchiveResult<()> {
    let mut file = open_source(path, inspected, "TAR")?;
    if !crate::fs::unchanged_file(inspected, &file.metadata()?) {
        return Err(std::io::Error::other("TAR source changed before reading").into());
    }
    header.set_size(inspected.len());
    let reader = ExactLength {
        file: &mut file,
        remaining: inspected.len(),
    };
    archive.append_data(header, entry_name, reader)?;
    if !crate::fs::unchanged_file(inspected, &file.metadata()?) {
        return Err(std::io::Error::other("TAR source changed while reading").into());
    }
    Ok(())
}

/// Yields exactly `remaining` bytes of a file: never more, and an error
/// rather than a short end if the file shrank.
struct ExactLength<'a> {
    file: &'a mut File,
    remaining: u64,
}

impl Read for ExactLength<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 || buffer.is_empty() {
            return Ok(0);
        }
        let limit = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let read = self.file.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(std::io::Error::other("TAR source changed while reading"));
        }
        self.remaining -= read as u64;
        Ok(read)
    }
}
