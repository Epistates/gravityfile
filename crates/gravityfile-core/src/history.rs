//! Scan history: one summary line per full scan, appended to `history.jsonl`
//! in the data directory, so a place's growth can be followed over time.
//!
//! The file is JSON lines, read back leniently: a line that cannot be parsed,
//! perhaps written by a newer version, is skipped rather than failing the
//! whole history. It is trimmed to its newest half when it passes 4 MiB.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::FileTree;

/// The size at which the history is trimmed to its newest half.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// How many of the root's largest entries a record keeps.
pub const TOP_ENTRIES: usize = 20;

/// The summary of one scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// When the scan finished.
    #[serde(with = "crate::time_serde")]
    pub at: SystemTime,
    #[serde(with = "crate::path_serde")]
    pub root: PathBuf,
    /// Sizes are file lengths rather than disk usage.
    pub apparent: bool,
    pub size: u64,
    pub files: u64,
    pub directories: u64,
    /// The largest entries directly under the root, largest first.
    pub top: Vec<TopEntry>,
}

/// One of the largest entries under the root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopEntry {
    #[serde(with = "crate::path_serde")]
    pub name: PathBuf,
    pub size: u64,
}

impl Record {
    /// The summary of `tree`.
    pub fn of(tree: &FileTree) -> Self {
        let mut top: Vec<TopEntry> = tree
            .root
            .children
            .iter()
            .map(|child| TopEntry {
                name: PathBuf::from(child.file_name()),
                size: child.size,
            })
            .collect();
        top.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        top.truncate(TOP_ENTRIES);
        Self {
            at: tree.scanned_at,
            root: tree.root_path.clone(),
            apparent: tree.config.apparent_size,
            size: tree.root.size,
            files: tree.stats.total_files,
            directories: tree.stats.total_dirs.saturating_sub(1),
            top,
        }
    }

    /// Whether the two records measured the same place the same way, so
    /// their sizes can be compared.
    pub fn comparable(&self, other: &Self) -> bool {
        self.root == other.root && self.apparent == other.apparent
    }

    /// The top entry whose size changed most since `earlier`, and by how
    /// much; entries missing on one side count as zero there.
    pub fn largest_change<'a>(&'a self, earlier: &'a Self) -> Option<(&'a Path, i128)> {
        let size_in = |record: &Self, name: &Path| {
            record
                .top
                .iter()
                .find(|entry| entry.name == name)
                .map_or(0, |entry| i128::from(entry.size))
        };
        self.top
            .iter()
            .map(|entry| entry.name.as_path())
            .chain(earlier.top.iter().map(|entry| entry.name.as_path()))
            .map(|name| (name, size_in(self, name) - size_in(earlier, name)))
            .filter(|(_, change)| *change != 0)
            .max_by_key(|(name, change)| (change.unsigned_abs(), std::cmp::Reverse(*name)))
    }
}

/// Append `record` to the history at `file`, creating it and its directory.
///
/// Appends and trims from different processes are serialized by a lock file
/// beside the history, so a trim never loses a record appended meanwhile. A
/// trim that fails (a full disk, say) does not fail the append: the record is
/// already written, and the next append tries the trim again.
pub fn append(file: &Path, record: &Record) -> std::io::Result<()> {
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let _lock = lock(file);
    // One write per record keeps appends that are not locked (an older
    // version) from interleaving.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(&line)?;
    if std::fs::metadata(file).is_ok_and(|metadata| metadata.len() > MAX_BYTES) {
        let _ = trim(file);
    }
    Ok(())
}

/// Exclusive hold on the history until dropped. `None` where the filesystem
/// cannot lock, which leaves the history as safe as it was without a lock.
fn lock(file: &Path) -> Option<std::fs::File> {
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    // Windows refuses to lock a file opened for append alone, so it is opened
    // for reading too.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(name)
        .ok()?;
    lock.lock().ok()?;
    Some(lock)
}

/// Keep the newer half of the history. The caller holds the lock.
fn trim(file: &Path) -> std::io::Result<()> {
    let text = std::fs::read_to_string(file)?;
    let lines: Vec<&str> = text.lines().collect();
    let kept = lines[lines.len() / 2..].join("\n") + "\n";
    let mut staged = file.as_os_str().to_owned();
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = PathBuf::from(staged);
    let result = std::fs::write(&staged, kept).and_then(|()| std::fs::rename(&staged, file));
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}

/// Every record for `root`, oldest first, or for every root when `None`. A
/// missing history is empty.
pub fn read(file: &Path, root: Option<&Path>) -> std::io::Result<Vec<Record>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut records: Vec<Record> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Record>(line).ok())
        .filter(|record| root.is_none_or(|root| record.root == root))
        .collect();
    // Appends from several processes can land slightly out of order.
    records.sort_by_key(|record| record.at);
    Ok(records)
}

/// The latest record comparable with `record` from before it, at least
/// `min_gap` earlier so a rescan moments later is not the baseline.
pub fn previous<'a>(
    records: &'a [Record],
    record: &Record,
    min_gap: Duration,
) -> Option<&'a Record> {
    records
        .iter()
        .rev()
        .filter(|earlier| earlier.comparable(record))
        .find(|earlier| {
            earlier.at < record.at
                && record
                    .at
                    .duration_since(earlier.at)
                    .is_ok_and(|gap| gap >= min_gap)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(root: &str, days: u64, size: u64, top: &[(&str, u64)]) -> Record {
        Record {
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 * days),
            root: PathBuf::from(root),
            apparent: false,
            size,
            files: 1,
            directories: 0,
            top: top
                .iter()
                .map(|(name, size)| TopEntry {
                    name: PathBuf::from(name),
                    size: *size,
                })
                .collect(),
        }
    }

    #[test]
    fn records_append_and_read_back_per_root_in_time_order() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("data/history.jsonl");
        let later = record("/home", 9, 300, &[("a", 200)]);
        let earlier = record("/home", 2, 100, &[("a", 50)]);
        let other = record("/srv", 5, 7, &[]);
        for record in [&later, &other, &earlier] {
            append(&file, record).unwrap();
        }
        // A line from elsewhere is skipped, not fatal.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"{\"unexpected\":true}\nnot json\n")
            .unwrap();
        assert_eq!(
            read(&file, Some(Path::new("/home"))).unwrap(),
            [earlier, later]
        );
        assert_eq!(read(&file, None).unwrap().len(), 3);
        assert!(
            read(&directory.path().join("missing"), None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_history_is_trimmed_to_its_newer_half() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("history.jsonl");
        // Large records, so the limit is reached in about a hundred appends.
        let bulky: Vec<(String, u64)> = (0..TOP_ENTRIES)
            .map(|n| (format!("{n:0>2000}"), 1))
            .collect();
        let top: Vec<(&str, u64)> = bulky
            .iter()
            .map(|(name, size)| (name.as_str(), *size))
            .collect();
        let length = || std::fs::metadata(&file).map_or(0, |metadata| metadata.len());
        let mut day = 0;
        loop {
            let before = length();
            day += 1;
            append(&file, &record("/home", day, day, &top)).unwrap();
            if length() < before {
                break;
            }
            assert!(day < 1_000, "the history never shrank");
        }
        let kept = read(&file, None).unwrap();
        assert!(length() <= MAX_BYTES);
        assert!(kept.len() < day as usize / 2 + 2, "about half was dropped");
        assert_eq!(kept.last().unwrap().size, day, "the newest record survives");
    }

    #[test]
    fn the_history_lock_is_taken_and_excludes_another_holder() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("history.jsonl");
        // Windows cannot lock a file opened for append alone; without a lock
        // the history is written unprotected, so it must be held here.
        let held = lock(&file).expect("the history lock can be taken");
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        let other = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(name)
            .unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(held);
        other.try_lock().expect("free once released");
    }

    #[test]
    fn concurrent_appends_survive_trimming_and_a_failed_trim_is_not_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("history.jsonl");
        let bulky: Vec<(String, u64)> = (0..TOP_ENTRIES)
            .map(|n| (format!("{n:0>2000}"), 1))
            .collect();
        let top: Vec<(&str, u64)> = bulky
            .iter()
            .map(|(name, size)| (name.as_str(), *size))
            .collect();
        // Several writers push the file over the limit repeatedly, so trims
        // race appends; every writer's newest record must still be there.
        let writers = 8u64;
        let per_writer = 200u64;
        let start = std::sync::Barrier::new(writers as usize);
        std::thread::scope(|scope| {
            for writer in 0..writers {
                let (file, top, start) = (&file, &top, &start);
                scope.spawn(move || {
                    start.wait();
                    for n in 0..per_writer {
                        let mut record = record("/home", writer * 1_000 + n, writer, top);
                        record.files = n;
                        append(file, &record).unwrap();
                    }
                });
            }
        });
        // What a trim promises is not that a writer's newest record stays: it
        // keeps the newer half of the file, so a writer that finishes early
        // can lose every record to the later ones. What it must never do is
        // lose, tear or reorder an append made meanwhile. So: every line is a
        // whole record, and each writer's survivors are an unbroken run, in
        // order, up to its newest.
        let text = std::fs::read_to_string(&file).unwrap();
        let lines = text.lines().count();
        let records = read(&file, None).unwrap();
        assert!(!records.is_empty());
        assert_eq!(records.len(), lines, "a line is torn or unreadable");
        for writer in 0..writers {
            let kept: Vec<u64> = records
                .iter()
                .filter(|record| record.size == writer)
                .map(|record| record.files)
                .collect();
            if let Some(&last) = kept.last() {
                assert_eq!(last, per_writer - 1, "writer {writer}'s newest was lost");
                assert!(
                    kept.windows(2).all(|pair| pair[1] == pair[0] + 1),
                    "writer {writer}'s records have a gap or are out of order: {kept:?}"
                );
            }
        }
        assert!(std::fs::metadata(&file).unwrap().len() <= MAX_BYTES);
        let leftovers: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // A trim that cannot finish leaves the appended record in place and
        // the append successful.
        let blocked = directory.path().join("blocked.jsonl");
        let mut filler = vec![b'x'; MAX_BYTES as usize];
        filler.push(b'\n');
        std::fs::write(&blocked, filler).unwrap();
        let mut staged = blocked.as_os_str().to_owned();
        staged.push(format!(".{}.tmp", std::process::id()));
        std::fs::create_dir(&staged).unwrap();
        std::fs::create_dir(blocked.with_extension("jsonl.tmp")).unwrap();
        append(&blocked, &record("/home", 1, 7, &[])).unwrap();
        assert_eq!(read(&blocked, None).unwrap()[0].size, 7);
    }

    #[test]
    fn times_before_1970_are_recorded() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("history.jsonl");
        let mut early = record("/home", 0, 5, &[]);
        early.at = SystemTime::UNIX_EPOCH - Duration::from_secs(86_400);
        append(&file, &early).unwrap();
        assert_eq!(read(&file, None).unwrap(), [early]);
    }

    #[test]
    fn the_previous_record_is_comparable_and_old_enough() {
        let records = [
            record("/home", 1, 100, &[]),
            record("/srv", 2, 5, &[]),
            Record {
                apparent: true,
                ..record("/home", 3, 90, &[])
            },
            record("/home", 4, 150, &[]),
        ];
        // Ten minutes after the latest scan.
        let mut now = record("/home", 4, 160, &[]);
        now.at += Duration::from_secs(600);
        let previous =
            |gap| super::previous(&records, &now, Duration::from_secs(gap)).map(|r| r.size);
        assert_eq!(previous(0), Some(150));
        assert_eq!(
            previous(3600),
            Some(100),
            "skips a scan moments ago and other measures"
        );
        assert_eq!(previous(86_400 * 10), None);
    }

    #[test]
    fn the_largest_change_is_found_among_top_entries() {
        let earlier = record("/home", 1, 0, &[("Library", 100), ("old", 40), ("same", 5)]);
        let later = record("/home", 2, 0, &[("Library", 130), ("new", 60), ("same", 5)]);
        assert_eq!(later.largest_change(&earlier), Some((Path::new("new"), 60)));
        assert_eq!(later.largest_change(&later), None);
    }
}
