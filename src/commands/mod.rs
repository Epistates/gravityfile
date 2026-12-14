//! One module per subcommand.

pub mod age;
pub mod diff;
pub mod duplicates;
pub mod export;
pub mod history;
pub mod scan;
pub mod shell;

use color_eyre::Result;
use color_eyre::eyre::{Context as _, eyre};
use gravityfile_core::units::Units;
use gravityfile_core::{FileTree, escape_filename};
use tokio_util::sync::CancellationToken;

use crate::cli::ScanArgs;
use crate::style::Styles;

/// What every report command shares.
pub struct Context {
    pub cancel: CancellationToken,
    pub units: Units,
    /// Styles for standard output.
    pub out: Styles,
    /// Styles for standard error.
    pub err: Styles,
}

impl Context {
    #[cfg(test)]
    pub fn plain(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            units: Units::Si,
            out: Styles::plain(),
            err: Styles::plain(),
        }
    }

    pub fn size(&self, bytes: u64) -> String {
        gravityfile_core::units::format_size(bytes, self.units)
    }
}

/// `at` in the local time zone, formatted with the `strftime` pattern
/// `format`; a time outside the supported calendar range reads as unknown.
pub fn local_time(at: std::time::SystemTime, format: &str) -> String {
    jiff::Timestamp::try_from(at).map_or_else(
        |_| "an unknown time".to_string(),
        |timestamp| {
            timestamp
                .to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(format)
                .to_string()
        },
    )
}

/// `count` followed by the singular or plural noun: `1 file`, `2,048 files`.
pub fn counted(count: u64, one: &str, many: &str) -> String {
    let noun = if count == 1 { one } else { many };
    format!("{} {noun}", gravityfile_core::units::format_count(count))
}

/// Whether `args` names a saved snapshot rather than a directory to scan.
pub fn is_snapshot(args: &ScanArgs) -> bool {
    std::fs::metadata(&args.path).is_ok_and(|metadata| metadata.is_file())
}

/// Scan the directory named by `args`, or read the snapshot it names.
pub fn scan_tree(args: &ScanArgs, context: &Context) -> Result<FileTree> {
    if is_snapshot(args) {
        let ignored = args.walk_only_options();
        if !ignored.is_empty() {
            return Err(eyre!(
                "{} cannot be used with a snapshot, which was already scanned",
                ignored.join(", ")
            ));
        }
        let options = gravityfile_scan::snapshot::ImportOptions {
            apparent: args.apparent_size,
            count_hard_links: args.count_links,
            max_entries: args.max_entries,
        };
        return gravityfile_scan::snapshot::read(&args.path, &options)
            .wrap_err_with(|| format!("cannot load {}", escape_filename(args.path.as_os_str())));
    }
    let root = dunce::canonicalize(&args.path)
        .wrap_err_with(|| format!("cannot open {}", escape_filename(args.path.as_os_str())))?;
    let config = args.config(&root);
    crate::progress::scan(&config, &context.cancel, context.units)
        .wrap_err_with(|| format!("cannot scan {}", escape_filename(root.as_os_str())))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::local_time;

    /// Local dates read `YYYY-MM-DD HH:MM`, whatever the zone, with the day
    /// within a zone's offset of the UTC one.
    #[test]
    fn local_times_keep_the_report_format() {
        let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000); // 2023-11-14 22:13:20 UTC
        let text = local_time(at, "%Y-%m-%d %H:%M");
        let (date, clock) = text.split_once(' ').unwrap();
        assert!(["2023-11-14", "2023-11-15"].contains(&date), "{text}");
        let (hour, minute) = clock.split_once(':').unwrap();
        assert_eq!((hour.len(), minute.len()), (2, 2), "{text}");
        assert!(
            local_time(at, "%Y-%m-%d").starts_with("2023-11-1"),
            "{text}"
        );
        // Before 1970 is a real date.
        let early = local_time(UNIX_EPOCH - Duration::from_secs(86_400 * 365), "%Y");
        assert!(["1968", "1969"].contains(&early.as_str()), "{early}");
    }

    /// A time beyond the calendar must not panic: a snapshot is untrusted.
    #[test]
    fn a_time_beyond_the_calendar_reads_as_unknown() {
        // The furthest time this platform can hold: Windows stops near the
        // year 30800, which is still past the calendar's 9999.
        let far = [u64::MAX / 2, 1 << 39]
            .into_iter()
            .find_map(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
            .expect("a time past the year 9999");
        assert_eq!(local_time(far, "%Y-%m-%d"), "an unknown time");
    }
}
