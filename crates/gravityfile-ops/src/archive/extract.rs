//! Format decoders. Each writes into a fresh, private staging directory and
//! enforces path containment and [`ExtractLimits`] on bytes actually written.

use std::cell::{Cell, RefCell};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;

use crate::fs::{available_space, resolves_within};

use super::{
    ArchiveError, ArchiveFormat, ArchiveInput, ArchiveResult, ExtractLimits,
    MAX_SYMLINK_TARGET_BYTES, MAX_TAR_ENTRY_METADATA_READ_BYTES, MAX_TAR_METADATA_READ_BYTES,
    MAX_XZ_DECODER_MEMORY, MAX_ZIP_METADATA_READ_BYTES, check_cancel, invalid_data, parser_budget,
};

/// Output the decoder may produce before the compression ratio is judged:
/// small archives compress anything well, and are bounded by the size limits.
const RATIO_GRACE_BYTES: u64 = 1024 * 1024 * 1024;
/// Free space that must remain on the destination filesystem.
const FREE_SPACE_RESERVE: u64 = 64 * 1024 * 1024;
/// How often (in decoded bytes) free space is re-checked.
const FREE_SPACE_CHECK_INTERVAL: u64 = 64 * 1024 * 1024;
/// Largest window a zstd frame may ask the decoder to allocate (2^27 bytes,
/// zstd's own default). Larger windows are legitimate only for archives made
/// with `--long=28` or more.
const ZSTD_WINDOW_LOG_MAX: u32 = 27;

/// Decode `input` into the empty directory `destination`, returning every
/// path written.
pub(super) fn decode(
    format: ArchiveFormat,
    input: File,
    destination: &Path,
    limits: &ExtractLimits,
    cancel: &CancellationToken,
) -> ArchiveResult<Vec<PathBuf>> {
    decode_with_grace(
        format,
        input,
        destination,
        limits,
        cancel,
        RATIO_GRACE_BYTES,
    )
}

pub(super) fn decode_with_grace(
    format: ArchiveFormat,
    input: File,
    destination: &Path,
    limits: &ExtractLimits,
    cancel: &CancellationToken,
    ratio_grace: u64,
) -> ArchiveResult<Vec<PathBuf>> {
    if format == ArchiveFormat::Zip {
        return extract_zip_with_metadata_budget(
            input,
            destination,
            MAX_ZIP_METADATA_READ_BYTES,
            limits,
            cancel,
        );
    }
    let compressed = Rc::new(Cell::new(0u64));
    let trip = Rc::new(RefCell::new(None));
    let tar = |reader: Box<dyn Read>, measured: bool| {
        let guard = StreamGuard {
            reader,
            destination: destination.to_path_buf(),
            compressed: measured.then(|| compressed.clone()),
            produced: 0,
            next_space_check: 0,
            // Headers, padding and extension records ride on top of the
            // payload the total limit is about.
            max_stream: limits
                .max_total_bytes
                .saturating_add(limits.max_entries.saturating_mul(1024))
                .saturating_add(MAX_TAR_METADATA_READ_BYTES + 1024 * 1024),
            max_ratio: limits.max_ratio,
            ratio_grace,
            reserve: FREE_SPACE_RESERVE,
            trip: trip.clone(),
        };
        extract_complete_tar_checked(
            ArchiveInput::new(guard, cancel),
            destination,
            limits,
            cancel,
        )
    };
    let counted = Counted {
        inner: input,
        count: compressed.clone(),
    };
    let result = match format {
        ArchiveFormat::Zip => unreachable!("handled above"),
        ArchiveFormat::Tar => tar(Box::new(counted), false),
        ArchiveFormat::TarGz => tar(Box::new(flate2::read::MultiGzDecoder::new(counted)), true),
        ArchiveFormat::TarBz2 => tar(Box::new(bzip2::read::MultiBzDecoder::new(counted)), true),
        ArchiveFormat::TarXz => {
            let stream = xz2::stream::Stream::new_stream_decoder(
                MAX_XZ_DECODER_MEMORY,
                xz2::stream::CONCATENATED,
            )
            .map_err(std::io::Error::other)?;
            tar(
                Box::new(xz2::read::XzDecoder::new_stream(counted, stream)),
                true,
            )
        }
        ArchiveFormat::TarZst => {
            let mut decoder = zstd::stream::read::Decoder::new(counted)?;
            // Bounds the decoder memory a hostile frame can demand.
            decoder.window_log_max(ZSTD_WINDOW_LOG_MAX)?;
            tar(Box::new(decoder), true)
        }
    };
    match result {
        // The guard stopped the stream; the reader error is only its echo.
        Err(_) if trip.borrow().is_some() => Err(trip.take().expect("checked above")),
        result => result,
    }
}

/// Counts the compressed bytes consumed from the archive file.
struct Counted<R> {
    inner: R,
    count: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(bytes)?;
        self.count.set(self.count.get().saturating_add(read as u64));
        Ok(read)
    }
}

/// Watches the decompressed TAR stream, which tar-rs consumes directly into
/// files: ends it when it outgrows the limits, compresses suspiciously well,
/// or is about to fill the disk.
pub(super) struct StreamGuard<R> {
    pub(super) reader: R,
    pub(super) destination: PathBuf,
    /// Compressed bytes read so far; `None` for an uncompressed TAR.
    pub(super) compressed: Option<Rc<Cell<u64>>>,
    pub(super) produced: u64,
    pub(super) next_space_check: u64,
    pub(super) max_stream: u64,
    pub(super) max_ratio: f64,
    pub(super) ratio_grace: u64,
    /// Free space that must remain.
    pub(super) reserve: u64,
    pub(super) trip: Rc<RefCell<Option<ArchiveError>>>,
}

impl<R> StreamGuard<R> {
    fn verify(&mut self) -> ArchiveResult<()> {
        if self.produced > self.max_stream {
            return Err(ArchiveError::DecompressionBomb(
                "Archive stream exceeded the total extraction limit".into(),
            ));
        }
        if let Some(compressed) = &self.compressed
            && self.produced > self.ratio_grace
        {
            let ratio = self.produced as f64 / compressed.get().max(1) as f64;
            if ratio > self.max_ratio {
                return Err(ArchiveError::DecompressionBomb(format!(
                    "Archive exceeds the maximum decompression ratio of {}:1",
                    self.max_ratio
                )));
            }
        }
        if self.produced >= self.next_space_check {
            self.next_space_check = self.produced.saturating_add(FREE_SPACE_CHECK_INTERVAL);
            // An unknown amount of space (unsupported platform) is not a failure.
            if let Ok(available) = available_space(&self.destination)
                && available < self.reserve
            {
                return Err(ArchiveError::Io(std::io::Error::new(
                    std::io::ErrorKind::StorageFull,
                    "Not enough free space to continue extracting",
                )));
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for StreamGuard<R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let read = self.reader.read(bytes)?;
        self.produced = self.produced.saturating_add(read as u64);
        if let Err(error) = self.verify() {
            let message = error.to_string();
            *self.trip.borrow_mut() = Some(error);
            return Err(std::io::Error::other(message));
        }
        Ok(read)
    }
}

fn path_error(message: &str, path: &Path) -> ArchiveError {
    invalid_data(format!("{message}: {}", path.display()))
}

/// Reject absolute paths, paths with a root or drive (`/etc` is not absolute
/// on Windows, but still escapes) and `..` components.
pub(super) fn validate_entry_path(path: &Path) -> ArchiveResult<()> {
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
    {
        return Err(path_error("Absolute path in archive", path));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(path_error("Path traversal attempt in archive", path));
    }
    Ok(())
}

/// The directory chain of the last entry whose parents were verified; entries
/// are usually grouped by directory, so most skip the walk.
///
/// Symlinks are never replaced during extraction, so a verified chain stays
/// valid for the whole archive.
pub(super) type VerifiedParent = Option<PathBuf>;

/// Create `entry`'s parent directories under `destination`, one component at
/// a time, never creating anything through a link that leaves `root`.
///
/// `create_dir_all` followed by a containment check is too late: a chained
/// link (`d/l1 -> ..`, `d/esc -> l1/../..`) lets it create directories
/// outside before the check fails.
pub(super) fn prepare_parent(
    destination: &Path,
    root: &Path,
    entry: &Path,
    verified: &mut VerifiedParent,
) -> ArchiveResult<()> {
    let Some(parent) = entry
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    if verified.as_deref() == Some(parent) {
        return Ok(());
    }
    let mut current = destination.to_path_buf();
    for component in parent.components() {
        match component {
            Component::Normal(name) => current.push(name),
            Component::CurDir => continue,
            _ => return Err(path_error("Path escapes destination", entry)),
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(metadata) if metadata.is_symlink() => {
                if !resolves_within(root, &current)? {
                    return Err(path_error("Path escapes destination", entry));
                }
                if !fs::metadata(&current).is_ok_and(|target| target.is_dir()) {
                    return Err(path_error("Archive entry parent is not a directory", entry));
                }
            }
            Ok(_) => {
                return Err(path_error("Archive entry parent is not a directory", entry));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    *verified = Some(parent.to_path_buf());
    Ok(())
}

/// Where an entry goes, without a trailing slash: `link/` would be resolved
/// through a symlink named `link`, hiding it from a link check.
fn entry_destination(destination: &Path, entry: &Path) -> PathBuf {
    destination.join(entry).components().collect()
}

/// Create the directory an entry names. An existing real directory is fine
/// (archives list directories twice); a file or link in the way is not.
fn create_directory(outpath: &Path, entry: &Path) -> ArchiveResult<()> {
    match fs::create_dir(outpath) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(outpath)?.is_dir() {
                Ok(())
            } else {
                Err(path_error(
                    "Directory entry overlaps an existing file or link",
                    entry,
                ))
            }
        }
        Err(error) => Err(error.into()),
    }
}

/// The modification time an entry recorded in its UTC extended timestamp
/// field (written by Info-ZIP, macOS and this crate). The plain DOS time has
/// no time zone and is not guessed at.
fn zip_modified_time<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    entry.extra_data_fields().find_map(|field| match field {
        zip::extra_fields::ExtraField::ExtendedTimestamp(timestamp) => timestamp
            .mod_time()
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(u64::from(seconds))),
        _ => None,
    })
}

/// Copy while enforcing per-entry and cumulative limits on bytes written,
/// since declared sizes are attacker-controlled.
pub(super) fn copy_with_limit<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    already_extracted: u64,
    entry_name: &str,
    limits: &ExtractLimits,
) -> ArchiveResult<u64> {
    let mut buffer = [0u8; 64 * 1024];
    let mut written: u64 = 0;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(written);
        }
        written = written.saturating_add(count as u64);
        if written > limits.max_entry_bytes {
            return Err(ArchiveError::DecompressionBomb(format!(
                "Entry '{entry_name}' extracted past the per-entry limit of {} bytes",
                limits.max_entry_bytes
            )));
        }
        if already_extracted.saturating_add(written) > limits.max_total_bytes {
            return Err(ArchiveError::DecompressionBomb(format!(
                "Archive exceeded the total extraction limit of {} bytes",
                limits.max_total_bytes
            )));
        }
        writer.write_all(&buffer[..count])?;
    }
}

pub(super) fn extract_zip_with_metadata_budget(
    file: File,
    destination: &Path,
    metadata_read_bytes: u64,
    limits: &ExtractLimits,
    cancel: &CancellationToken,
) -> ArchiveResult<Vec<PathBuf>> {
    let budget = parser_budget::MetadataBudget::new(metadata_read_bytes);
    let parsed = super::open_zip(budget.wrap(ArchiveInput::new(file, cancel)));
    // The parser may retry and report an earlier error; keep the budget diagnosis.
    if budget.exhausted() {
        return Err(ArchiveError::DecompressionBomb(format!(
            "ZIP metadata parsing exceeds read budget of {metadata_read_bytes} bytes"
        )));
    }
    let mut archive = parsed?;
    budget.finish_metadata();
    let root = dunce::canonicalize(destination)?;

    if archive.len() as u64 > limits.max_entries {
        return Err(ArchiveError::DecompressionBomb(format!(
            "Archive exceeds maximum entry count of {}",
            limits.max_entries
        )));
    }
    let mut declared_total = 0;
    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let entry = archive.by_index_raw(index)?;
        declared_total = validate_zip_sizes(
            entry.compressed_size(),
            entry.size(),
            declared_total,
            &entry.name()?,
            limits,
        )?;
    }

    // The declared total is verified against the limits above; the disk must
    // hold it too.
    if let Ok(available) = available_space(destination)
        && declared_total.saturating_add(FREE_SPACE_RESERVE) > available
    {
        return Err(ArchiveError::Io(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            format!("Not enough free space: the archive expands to {declared_total} bytes"),
        )));
    }

    let mut extracted = Vec::new();
    let mut written_total: u64 = 0;
    let mut verified = None;
    // Directory times are set once their contents exist.
    let mut directory_times: Vec<(PathBuf, SystemTime)> = Vec::new();
    // Symlinks go last so none can redirect a later write.
    let mut symlinks = Vec::new();
    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive.by_index(index)?;
        let entry_path = entry
            .enclosed_name()
            .ok_or_else(|| invalid_data("Invalid file path in archive"))?;
        validate_entry_path(&entry_path)?;
        if skip_archive_root(&entry_path, entry.is_dir())? {
            continue;
        }
        if entry.is_symlink() {
            symlinks.push(index);
            continue;
        }
        let outpath = entry_destination(destination, &entry_path);
        prepare_parent(destination, &root, &entry_path, &mut verified)?;
        let modified = zip_modified_time(&entry);
        if entry.is_dir() {
            create_directory(&outpath, &entry_path)?;
            if let Some(modified) = modified {
                directory_times.push((outpath.clone(), modified));
            }
        } else {
            // Never write over an earlier entry of the same name.
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&outpath)
                .map_err(|error| duplicate_or(error, &entry_path))?;
            written_total = written_total.saturating_add(copy_with_limit(
                &mut ArchiveInput::new(&mut entry, cancel),
                &mut output,
                written_total,
                &entry_path.display().to_string(),
                limits,
            )?);
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                // Never restore setuid/setgid/sticky bits.
                output.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
            }
            if let Some(modified) = modified {
                output.set_modified(modified)?;
            }
        }
        extracted.push(outpath);
    }

    for index in symlinks {
        check_cancel(cancel)?;
        let mut entry = archive.by_index(index)?;
        let entry_path = entry
            .enclosed_name()
            .ok_or_else(|| invalid_data("Invalid file path in archive"))?;
        let outpath = entry_destination(destination, &entry_path);
        prepare_parent(destination, &root, &entry_path, &mut verified)?;
        let mut target = Vec::new();
        let read = (&mut entry)
            .take(MAX_SYMLINK_TARGET_BYTES + 1)
            .read_to_end(&mut target)?;
        if read as u64 > MAX_SYMLINK_TARGET_BYTES {
            return Err(path_error("Symlink target too long", &entry_path));
        }
        let target = zip_symlink_target(&target)?;
        validate_symlink_target(target, &outpath, &root)?;
        create_symlink(target, &outpath).map_err(|error| duplicate_or(error, &entry_path))?;
        // The link as the kernel will follow it, chained links included. Checked
        // as each is made, so a later entry cannot be steered through it.
        verify_symlink(&root, &outpath, &entry_path)?;
        extracted.push(outpath);
    }

    for (directory, modified) in directory_times {
        fs::set_times(&directory, fs::FileTimes::new().set_modified(modified))?;
    }
    super::reject_escaping_links(&root, cancel)?;
    Ok(extracted)
}

/// An `AlreadyExists` error becomes a statement about the archive.
fn duplicate_or(error: std::io::Error, entry: &Path) -> ArchiveError {
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        path_error("Archive contains a duplicate entry", entry)
    } else {
        error.into()
    }
}

/// Remove the freshly created symlink `outpath` and fail if it resolves
/// outside `root`.
fn verify_symlink(root: &Path, outpath: &Path, entry: &Path) -> ArchiveResult<()> {
    if resolves_within(root, outpath)? {
        return Ok(());
    }
    let _ = fs::remove_file(outpath);
    Err(path_error("Symlink escapes destination", entry))
}

pub(super) fn zip_symlink_target(bytes: &[u8]) -> std::io::Result<&Path> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ZIP symlink target is not UTF-8",
        )
    })?;
    if text.is_empty() || text.contains('\0') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "ZIP symlink target is empty or contains NUL",
        ));
    }
    // Whitespace is part of a filename, not padding.
    Ok(Path::new(text))
}

/// Check declared sizes before invoking a ZIP entry decoder.
pub(super) fn validate_zip_sizes(
    compressed: u64,
    uncompressed: u64,
    total: u64,
    name: &str,
    limits: &ExtractLimits,
) -> ArchiveResult<u64> {
    if uncompressed > limits.max_entry_bytes
        || uncompressed > limits.max_total_bytes.saturating_sub(total)
    {
        return Err(ArchiveError::DecompressionBomb(format!(
            "ZIP entry '{name}' exceeds the per-entry or remaining extraction budget"
        )));
    }
    if compressed == 0 && uncompressed > 0 {
        return Err(ArchiveError::DecompressionBomb(format!(
            "ZIP entry '{name}' declares nonempty output with zero compressed bytes"
        )));
    }
    if compressed > 0 && uncompressed as f64 / compressed as f64 > limits.max_ratio {
        return Err(ArchiveError::DecompressionBomb(format!(
            "ZIP entry '{name}' exceeds the maximum decompression ratio of {}:1",
            limits.max_ratio
        )));
    }
    Ok(total + uncompressed)
}

/// Decode a TAR stream, then drain the decoder so compression checksums and
/// trailers are verified. Bounded zero padding is allowed; data is not.
#[cfg(test)]
pub(super) fn extract_complete_tar<R: Read>(
    reader: R,
    destination: &Path,
    limits: &ExtractLimits,
) -> ArchiveResult<Vec<PathBuf>> {
    extract_complete_tar_checked(reader, destination, limits, &CancellationToken::new())
}

pub(super) fn extract_complete_tar_checked<R: Read>(
    mut reader: R,
    destination: &Path,
    limits: &ExtractLimits,
    cancel: &CancellationToken,
) -> ArchiveResult<Vec<PathBuf>> {
    let extracted = extract_tar_core(
        &mut reader,
        destination,
        MAX_TAR_METADATA_READ_BYTES,
        MAX_TAR_ENTRY_METADATA_READ_BYTES,
        limits,
        cancel,
    )?;
    const MAX_PADDING: usize = 1024 * 1024;
    let mut padding = 0usize;
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(extracted);
        }
        padding += count;
        if padding > MAX_PADDING {
            return Err(ArchiveError::DecompressionBomb(
                "TAR trailing padding exceeds 1 MiB".into(),
            ));
        }
        if buffer[..count].iter().any(|byte| *byte != 0) {
            return Err(invalid_data("Nonzero data follows the TAR end marker"));
        }
    }
}

/// First-line symlink check at decode time: no absolute targets, and no
/// lexical escape. The target may never climb above `root`, not even to come
/// back down by name: `a -> ../payload/x` would point somewhere else once the
/// staging directory is renamed into place. The kernel-accurate check follows
/// each link once it exists.
fn validate_symlink_target(target: &Path, outpath: &Path, root: &Path) -> ArchiveResult<()> {
    if target.is_absolute()
        || target
            .components()
            .any(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
    {
        return Err(path_error("Symlink with absolute target rejected", target));
    }
    let parent = outpath.parent().unwrap_or(root);
    let parent = dunce::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let Ok(inside) = parent.strip_prefix(root) else {
        return Err(path_error("Symlink escapes destination", target));
    };
    let mut depth = inside.components().count();
    for component in target.components() {
        match component {
            Component::ParentDir => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| path_error("Symlink escapes destination", target))?;
            }
            Component::Normal(_) => depth += 1,
            _ => {}
        }
    }
    Ok(())
}

/// TAR hard links name archive-root-relative regular files already extracted.
pub(super) fn validate_tar_hardlink_target(target: &Path, root: &Path) -> ArchiveResult<()> {
    if target.is_absolute()
        || target
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(invalid_data(
            "TAR hard-link target must be relative to the archive root without parent traversal",
        ));
    }
    let path = root.join(target);
    if !fs::symlink_metadata(&path)?.is_file() || !dunce::canonicalize(&path)?.starts_with(root) {
        return Err(invalid_data(
            "TAR hard-link target must be an extracted regular file inside the archive root",
        ));
    }
    Ok(())
}

/// Root-directory entries (`./`) belong to the host and are skipped.
pub(super) fn skip_archive_root(path: &Path, is_directory: bool) -> ArchiveResult<bool> {
    let is_root = path
        .components()
        .all(|component| matches!(component, Component::CurDir));
    if is_root && !is_directory {
        return Err(invalid_data(
            "Archive entry resolves to the extraction root but is not a directory",
        ));
    }
    Ok(is_root)
}

#[cfg(test)]
pub(super) fn extract_tar_from_reader<R: Read>(
    reader: R,
    destination: &Path,
    limits: &ExtractLimits,
) -> ArchiveResult<Vec<PathBuf>> {
    extract_tar_with_metadata_budget(
        reader,
        destination,
        MAX_TAR_METADATA_READ_BYTES,
        MAX_TAR_ENTRY_METADATA_READ_BYTES,
        limits,
    )
}

#[cfg(test)]
pub(super) fn extract_tar_with_metadata_budget<R: Read>(
    reader: R,
    destination: &Path,
    total_budget: u64,
    entry_budget: u64,
    limits: &ExtractLimits,
) -> ArchiveResult<Vec<PathBuf>> {
    extract_tar_core(
        reader,
        destination,
        total_budget,
        entry_budget,
        limits,
        &CancellationToken::new(),
    )
}

fn extract_tar_core<R: Read>(
    reader: R,
    destination: &Path,
    total_budget: u64,
    entry_budget: u64,
    limits: &ExtractLimits,
    cancel: &CancellationToken,
) -> ArchiveResult<Vec<PathBuf>> {
    let budget = parser_budget::MetadataBudget::new(total_budget);
    let mut archive = tar::Archive::new(budget.wrap(reader));
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    // An entry never replaces an earlier file or link: replacing a symlink
    // after it was validated is how an archive redirects later writes.
    archive.set_overwrite(false);
    let root = dunce::canonicalize(destination)?;

    let mut extracted = Vec::new();
    // Directory modes are applied after every entry is written and every
    // link checked, so a read-only directory never blocks its own contents
    // and a mode never lands through a link.
    let mut directory_modes: Vec<(PathBuf, u32)> = Vec::new();
    let mut verified = None;
    let mut entry_count: u64 = 0;
    let mut written_total: u64 = 0;

    let mut entries = archive.entries()?;
    loop {
        budget.resume_metadata(entry_budget);
        let next = entries.next();
        if budget.exhausted() {
            return Err(ArchiveError::DecompressionBomb(format!(
                "TAR metadata exceeds cumulative {total_budget}-byte or per-entry {entry_budget}-byte read budget"
            )));
        }
        budget.finish_metadata();
        let Some(entry) = next else { break };
        let mut entry = entry?;
        check_cancel(cancel)?;

        entry_count += 1;
        if entry_count > limits.max_entries {
            return Err(ArchiveError::DecompressionBomb(format!(
                "Archive exceeds maximum entry count of {}",
                limits.max_entries
            )));
        }

        let entry_type = entry.header().entry_type();
        // A PAX global header describes the archive; it creates nothing.
        if entry_type.is_pax_global_extensions() {
            continue;
        }
        let entry_path = entry.path()?.into_owned();
        validate_entry_path(&entry_path)?;
        if skip_archive_root(&entry_path, entry_type.is_dir())? {
            continue;
        }
        if entry_type.is_fifo()
            || entry_type.is_character_special()
            || entry_type.is_block_special()
        {
            return Err(path_error(
                "Unsupported special-file TAR entry",
                &entry_path,
            ));
        }

        // The effective size includes sparse extents and PAX overrides.
        let declared = entry.size();
        if declared > limits.max_entry_bytes
            || declared > limits.max_total_bytes.saturating_sub(written_total)
        {
            return Err(ArchiveError::DecompressionBomb(format!(
                "Entry '{}' effective size {declared} exceeds the per-entry or remaining extraction budget",
                entry_path.display(),
            )));
        }

        let outpath = entry_destination(destination, &entry_path);
        prepare_parent(destination, &root, &entry_path, &mut verified)?;

        if entry_type.is_dir() {
            create_directory(&outpath, &entry_path)?;
            directory_modes.push((
                outpath.clone(),
                entry.header().mode().unwrap_or(0o755) & 0o777,
            ));
            extracted.push(outpath);
            continue;
        }

        if entry_type.is_symlink() || entry_type.is_hard_link() {
            let Ok(Some(target)) = entry.link_name() else {
                return Err(path_error(
                    "Link entry has an unreadable or missing target",
                    &entry_path,
                ));
            };
            if entry_type.is_hard_link() {
                validate_tar_hardlink_target(&target, &root)?;
            } else {
                validate_symlink_target(&target, &outpath, &root)?;
            }
        }

        // `unpack_in` resolves hard links against the archive root and
        // re-validates containment.
        if !entry.unpack_in(destination)? {
            return Err(path_error(
                "TAR entry could not be safely unpacked",
                &entry_path,
            ));
        }
        if entry_type.is_symlink() {
            verify_symlink(&root, &outpath, &entry_path)?;
        }
        // Count bytes actually written: declared sizes are untrusted.
        let actual = fs::symlink_metadata(&outpath).map(|m| m.len()).unwrap_or(0);
        written_total = written_total.saturating_add(actual);
        if actual > limits.max_entry_bytes || written_total > limits.max_total_bytes {
            let _ = fs::remove_file(&outpath);
            return Err(ArchiveError::DecompressionBomb(format!(
                "Entry '{}' pushed extraction past its size limits",
                entry_path.display()
            )));
        }
        extracted.push(outpath);
    }

    // Every link is final now: check them all the way the kernel resolves
    // them before any mode is applied.
    super::reject_escaping_links(&root, cancel)?;
    apply_directory_modes(directory_modes, &root)?;
    Ok(extracted)
}

/// Set directory modes, deepest first so a parent that loses access does not
/// block its children. Only real directories inside `root` are touched: a
/// mode must never follow a link.
#[cfg(unix)]
fn apply_directory_modes(mut modes: Vec<(PathBuf, u32)>, root: &Path) -> ArchiveResult<()> {
    use std::os::unix::fs::PermissionsExt;
    modes.sort_by_key(|(directory, _)| std::cmp::Reverse(directory.components().count()));
    for (directory, mode) in modes {
        if !fs::symlink_metadata(&directory)?.is_dir()
            || !dunce::canonicalize(&directory)?.starts_with(root)
        {
            return Err(path_error("Directory entry was replaced", &directory));
        }
        fs::set_permissions(&directory, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_directory_modes(_modes: Vec<(PathBuf, u32)>, _root: &Path) -> ArchiveResult<()> {
    Ok(())
}

fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        // Resolve relative to the link's directory to choose the link kind.
        let resolved = link.parent().unwrap_or(Path::new("")).join(target);
        if resolved.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}
