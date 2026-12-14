//! Facets in a search query, alongside the text being searched for.
//!
//! `cache size>100mb age>30d type:f ext:log,tmp` finds files named like
//! `cache`, larger than 100 MB, unmodified for 30 days, ending in `.log` or
//! `.tmp`. A token that is not a well-formed facet is search text, so a
//! query never fails because of one.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gravityfile_core::units::{parse_age, parse_size};

/// What an index entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

/// One searchable entry.
#[derive(Debug, Clone)]
pub struct SearchEntry {
    pub path: PathBuf,
    /// The path as shown and matched, relative to where the search started.
    pub display: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: SystemTime,
}

impl SearchEntry {
    /// An entry with no size or age, for tests that only need names.
    #[cfg(test)]
    pub fn named(path: PathBuf, display: String, is_dir: bool) -> Self {
        Self {
            path,
            display,
            kind: if is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Directory
    }
}

/// The facets of a query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    min_size: Option<u64>,
    max_size: Option<u64>,
    older_than: Option<Duration>,
    newer_than: Option<Duration>,
    kinds: Vec<EntryKind>,
    extensions: Vec<String>,
}

impl Filter {
    /// Split a query into its facets and the remaining search text, with the
    /// spacing of what remains kept as typed (it matters in a regex).
    ///
    /// `short_names` allows the one-letter forms `t:` and `e:`. A pattern in a
    /// mode where those could be part of the text turns them off and keeps
    /// `type:`, `ext:`, `size` and `age`.
    pub fn parse(query: &str, short_names: bool) -> (Self, String) {
        let mut filter = Self::default();
        let mut text = String::with_capacity(query.len());
        let mut rest = query;
        while !rest.is_empty() {
            let token_start = rest.len() - rest.trim_start().len();
            let (space, tail) = rest.split_at(token_start);
            let token_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
            let (token, after) = tail.split_at(token_end);
            rest = after;
            if token.is_empty() || filter.apply(token, short_names) {
                continue;
            }
            if !text.is_empty() {
                text.push_str(space);
            }
            text.push_str(token);
        }
        (filter, text)
    }

    /// Whether the query had any facets.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Apply `token` if it is a facet; false leaves it as search text.
    fn apply(&mut self, token: &str, short_names: bool) -> bool {
        if let Some((key, values)) = token.split_once(':') {
            let values: Vec<String> = values
                .split(',')
                .filter(|value| !value.is_empty())
                .map(str::to_lowercase)
                .collect();
            match key {
                "type" | "t" if short_names || key == "type" => {
                    let kinds: Option<Vec<EntryKind>> = values
                        .iter()
                        .map(|value| match value.as_str() {
                            "f" | "file" => Some(EntryKind::File),
                            "d" | "dir" | "directory" => Some(EntryKind::Directory),
                            "l" | "link" | "symlink" => Some(EntryKind::Symlink),
                            _ => None,
                        })
                        .collect();
                    match kinds {
                        Some(kinds) if !kinds.is_empty() => self.kinds.extend(kinds),
                        _ => return false,
                    }
                }
                "ext" | "e" if !values.is_empty() && (short_names || key == "ext") => {
                    self.extensions.extend(
                        values
                            .into_iter()
                            .map(|value| value.trim_start_matches('.').to_string()),
                    )
                }
                _ => return false,
            }
            return true;
        }
        for key in ["size", "age"] {
            let Some(rest) = token.strip_prefix(key) else {
                continue;
            };
            // `>` and `<` exclude the bound itself; `>=` and `<=` include it.
            let (greater, inclusive, value) = if let Some(value) = rest.strip_prefix(">=") {
                (true, true, value)
            } else if let Some(value) = rest.strip_prefix('>') {
                (true, false, value)
            } else if let Some(value) = rest.strip_prefix("<=") {
                (false, true, value)
            } else if let Some(value) = rest.strip_prefix('<') {
                (false, false, value)
            } else {
                return false;
            };
            if key == "size" {
                let Ok(bytes) = parse_size(value) else {
                    return false;
                };
                // Several bounds on one side intersect: the tighter one wins.
                if greater {
                    let min = if inclusive {
                        bytes
                    } else {
                        bytes.saturating_add(1)
                    };
                    self.min_size = Some(self.min_size.map_or(min, |old| old.max(min)));
                } else if let Some(max) = if inclusive {
                    Some(bytes)
                } else {
                    bytes.checked_sub(1)
                } {
                    self.max_size = Some(self.max_size.map_or(max, |old| old.min(max)));
                } else {
                    // Nothing is smaller than zero bytes.
                    self.min_size = Some(1);
                    self.max_size = Some(0);
                }
            } else {
                let Ok(age) = parse_age(value) else {
                    return false;
                };
                // Bounds are kept inclusive; a strict one is nudged by the
                // smallest step so that the bound itself is excluded.
                if greater {
                    let older = if inclusive {
                        age
                    } else {
                        age.saturating_add(Duration::from_nanos(1))
                    };
                    self.older_than = Some(self.older_than.map_or(older, |old| old.max(older)));
                } else if let Some(newer) = if inclusive {
                    Some(age)
                } else {
                    age.checked_sub(Duration::from_nanos(1))
                } {
                    self.newer_than = Some(self.newer_than.map_or(newer, |old| old.min(newer)));
                } else {
                    // Nothing is newer than the instant itself.
                    self.older_than = Some(Duration::from_nanos(1));
                    self.newer_than = Some(Duration::ZERO);
                }
            }
            return true;
        }
        false
    }

    /// Whether `entry` passes every facet, ages measured from `now`.
    pub fn matches(&self, entry: &SearchEntry, now: SystemTime) -> bool {
        if self.min_size.is_some_and(|min| entry.size < min)
            || self.max_size.is_some_and(|max| entry.size > max)
        {
            return false;
        }
        if self.older_than.is_some() || self.newer_than.is_some() {
            // A modification time in the future counts as brand new.
            let age = now.duration_since(entry.modified).unwrap_or_default();
            if self.older_than.is_some_and(|older| age < older)
                || self.newer_than.is_some_and(|newer| age > newer)
            {
                return false;
            }
        }
        if !self.kinds.is_empty() && !self.kinds.contains(&entry.kind) {
            return false;
        }
        if !self.extensions.is_empty() {
            // Match the end of the file name, so `tar.gz` finds `a.tar.gz`
            // (the extension alone would be just `gz`). A name that is only
            // a dot and the extension is a hidden file without one.
            let name = Path::new(&entry.display)
                .file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if entry.is_dir()
                || !self.extensions.iter().any(|extension| {
                    name.len() > extension.len() + 1
                        && name.ends_with(extension.as_str())
                        && name[..name.len() - extension.len()].ends_with('.')
                })
            {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);

    fn entry(display: &str, kind: EntryKind, size: u64, days_old: u64) -> SearchEntry {
        SearchEntry {
            path: PathBuf::from(display),
            display: display.into(),
            kind,
            size,
            modified: SystemTime::UNIX_EPOCH + DAY * 1000 - DAY * days_old as u32,
        }
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + DAY * 1000
    }

    #[test]
    fn facets_are_removed_and_the_rest_is_text() {
        let (filter, text) =
            Filter::parse("cache size>100mb  age>30d type:f ext:.Log,tmp build", true);
        assert_eq!(text, "cache build");
        assert_eq!(filter.min_size, Some(100_000_001), "strictly larger");
        assert_eq!(
            filter.older_than,
            Some(DAY * 30 + Duration::from_nanos(1)),
            "strictly older"
        );
        assert_eq!(filter.kinds, [EntryKind::File]);
        assert_eq!(filter.extensions, ["log", "tmp"]);
    }

    #[test]
    fn malformed_facets_are_search_text() {
        for query in [
            "size>huge",
            "age>3m",
            "type:sock",
            "ext:",
            "colour:red",
            "size=5",
        ] {
            let (filter, text) = Filter::parse(query, true);
            assert!(filter.is_empty(), "{query}");
            assert_eq!(text, query);
        }
    }

    #[test]
    fn entries_must_pass_every_facet() {
        let (filter, _) = Filter::parse("size>=1kb size<1mb age<10d type:f ext:log", true);
        assert!(filter.matches(&entry("a/b.log", EntryKind::File, 5_000, 3), now()));
        assert!(filter.matches(&entry("a/b.LOG", EntryKind::File, 1_000, 3), now()));
        for rejected in [
            entry("a/b.log", EntryKind::File, 999, 3),
            entry("a/b.log", EntryKind::File, 1_000_000, 3),
            entry("a/b.log", EntryKind::File, 5_000, 11),
            entry("a/b.txt", EntryKind::File, 5_000, 3),
            entry("a/b.log", EntryKind::Directory, 5_000, 3),
            entry("a/b.log", EntryKind::Symlink, 5_000, 3),
        ] {
            assert!(!filter.matches(&rejected, now()), "{rejected:?}");
        }
    }

    #[test]
    fn a_future_modification_time_is_brand_new() {
        let (filter, _) = Filter::parse("age<1d", true);
        let mut future = entry("x", EntryKind::File, 1, 0);
        future.modified = now() + DAY;
        assert!(filter.matches(&future, now()));
    }

    #[test]
    fn spacing_in_the_search_text_is_kept() {
        let (filter, text) = Filter::parse("  a  b\tc size>1kb   d  ", true);
        assert!(!filter.is_empty());
        assert_eq!(text, "a  b\tc   d");
        let (_, text) = Filter::parse("a  +  b", true);
        assert_eq!(text, "a  +  b");
    }

    #[test]
    fn short_names_can_be_left_to_the_pattern() {
        for query in ["t:f", "e:log"] {
            let (filter, text) = Filter::parse(query, false);
            assert!(filter.is_empty(), "{query}");
            assert_eq!(text, query);
            assert!(!Filter::parse(query, true).0.is_empty(), "{query}");
        }
        let (filter, text) = Filter::parse("type:f ext:log size>1", false);
        assert_eq!(text, "");
        assert!(!filter.is_empty());
    }

    #[test]
    fn repeated_bounds_intersect() {
        let (filter, _) = Filter::parse("size>1mb size>10mb size<100mb size<50mb", true);
        assert_eq!(filter.min_size, Some(10_000_001));
        assert_eq!(filter.max_size, Some(49_999_999));
        let (filter, _) = Filter::parse("age>30d age>7d age<90d age<60d", true);
        assert_eq!(filter.older_than, Some(DAY * 30 + Duration::from_nanos(1)));
        assert_eq!(filter.newer_than, Some(DAY * 60 - Duration::from_nanos(1)));
    }

    #[test]
    fn age_bounds_are_strict_unless_inclusive() {
        let at_bound = entry("x", EntryKind::File, 1, 30);
        for (query, passes) in [
            ("age>30d", false),
            ("age>=30d", true),
            ("age<30d", false),
            ("age<=30d", true),
        ] {
            let (filter, _) = Filter::parse(query, true);
            assert_eq!(filter.matches(&at_bound, now()), passes, "{query}");
        }
    }

    #[test]
    fn compound_extensions_match_the_end_of_the_name() {
        let (filter, _) = Filter::parse("ext:tar.gz", true);
        assert!(filter.matches(&entry("backups/a.tar.gz", EntryKind::File, 1, 1), now()));
        assert!(filter.matches(&entry("a.TAR.GZ", EntryKind::File, 1, 1), now()));
        for rejected in ["a.gz", "a.tgz", "atar.gz", ".tar.gz", "tar.gz/a.txt"] {
            assert!(
                !filter.matches(&entry(rejected, EntryKind::File, 1, 1), now()),
                "{rejected}"
            );
        }
        let (plain, _) = Filter::parse("ext:gz", true);
        assert!(plain.matches(&entry("a.tar.gz", EntryKind::File, 1, 1), now()));
    }
}
