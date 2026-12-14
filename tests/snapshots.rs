//! The CLI's help and report text, pinned. After an intended change, review
//! the differences with `cargo insta review`.
//!
//! Reports read the ncdu dumps in `tests/fixtures/cli`, so sizes, ages and
//! paths are the same on every filesystem and every day. Unix only: the
//! dumps hold Unix paths.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

const GRAV: &str = env!("CARGO_BIN_EXE_grav");

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cli")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// What a terminal would show for `grav ARGS`: exit code, stdout, stderr,
/// with the fixture directory as `[FIXTURES]/`.
fn run(args: &[&str]) -> String {
    run_with(args, &[], &[])
}

/// As `run`, with extra environment variables and with each `(path, name)` in
/// `places` shown as `name`.
fn run_with(args: &[&str], environment: &[(&str, &Path)], places: &[(&Path, &str)]) -> String {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(GRAV)
        .args(args)
        // Isolate from the user's settings, history and environment.
        .env("GRAVITYFILE_HOME", home.path().join("home"))
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("COLUMNS")
        .env_remove("GRAVITYFILE_LOG_FILE")
        .env_remove("GRAVITYFILE_CWD_FILE")
        .envs(environment.iter().copied())
        .output()
        .expect("grav starts");
    let mut shown = format!(
        "exit: {}\n--- stdout\n{}--- stderr\n{}",
        output
            .status
            .code()
            .map_or("signal".into(), |code| code.to_string()),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    for (path, name) in places {
        shown = shown.replace(&*path.to_string_lossy(), name);
    }
    shown.replace(&fixture(""), "[FIXTURES]/")
}

fn settings(args: &[&str], places: &[(&Path, &str)]) -> insta::Settings {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("snapshots");
    settings.set_prepend_module_to_snapshot(false);
    let command = format!("grav {}", args.join(" "));
    let mut description = command.replace(&fixture(""), "");
    for (path, name) in places {
        description = description.replace(&*path.to_string_lossy(), name);
    }
    settings.set_description(description);
    settings.add_filter(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}", "[TIME]");
    // Reports name the version that wrote them.
    settings.add_filter(
        r#"("(?:tool_version|progver)":\s*)"[^"]*""#,
        r#"$1"[VERSION]""#,
    );
    settings
}

/// Snapshot `grav ARGS` under `name`. Times are local, so they become
/// `[TIME]`.
fn check(name: &str, args: &[&str]) {
    settings(args, &[]).bind(|| insta::assert_snapshot!(name, run(args)));
}

#[test]
fn help() {
    check("help", &["--help"]);
    for command in [
        "scan",
        "duplicates",
        "age",
        "diff",
        "history",
        "export",
        "init",
        "completions",
    ] {
        check(&format!("help-{command}"), &[command, "--help"]);
    }
}

#[test]
fn scan() {
    let before = fixture("before.json");
    check("scan", &["scan", &before]);
    check("scan-apparent", &["scan", "-A", &before]);
    check("scan-binary", &["scan", "--binary", &before]);
    check("scan-depth", &["scan", "--depth", "2", &before]);
    check("scan-top", &["scan", "--top", "3", &before]);
    check("scan-by-type", &["scan", "--by-type", &before]);
}

#[test]
fn age() {
    let before = fixture("before.json");
    check("age", &["age", &before]);
    check("age-stale", &["age", "--stale", "30d", &before]);
}

#[test]
fn diff() {
    let (before, after) = (fixture("before.json"), fixture("after.json"));
    check("diff", &["diff", &before, &after]);
    check("diff-reversed", &["diff", &after, &before]);
}

#[test]
fn errors() {
    check("error-missing-path", &["scan", "/nonexistent/gravityfile"]);
    check("error-ambiguous-age", &["age", "--stale", "6m"]);
    check(
        "error-scan-snapshot-explorer",
        &["--scan", &fixture("before.json")],
    );
}

#[test]
fn json_reports() {
    let (before, after) = (fixture("before.json"), fixture("after.json"));
    check("scan-json", &["scan", "-f", "json", &before]);
    check(
        "scan-top-json",
        &["scan", "--top", "3", "-f", "json", &before],
    );
    check(
        "scan-by-type-json",
        &["scan", "--by-type", "-f", "json", &before],
    );
    check("diff-json", &["diff", "-f", "json", &before, &after]);
}

#[test]
fn exports() {
    let before = fixture("before.json");
    check("export-json", &["export", &before]);
    check("export-ncdu", &["export", "-f", "ncdu", &before]);
}

#[test]
fn duplicates() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    std::fs::create_dir(root.join("copies")).unwrap();
    std::fs::write(root.join("original.bin"), vec![7u8; 5000]).unwrap();
    std::fs::write(root.join("copies/duplicate.bin"), vec![7u8; 5000]).unwrap();
    std::fs::write(root.join("copies/third.bin"), vec![7u8; 5000]).unwrap();
    std::fs::write(root.join("pair-a.txt"), "twelve bytes").unwrap();
    std::fs::write(root.join("pair-b.txt"), "twelve bytes").unwrap();
    std::fs::write(root.join("unique.txt"), "one of a kind").unwrap();
    let path = root.to_str().unwrap();
    for (name, args) in [
        (
            "duplicates",
            vec!["duplicates", "-A", "--min-size", "0", path],
        ),
        (
            "duplicates-limit",
            vec!["duplicates", "-A", "--min-size", "0", "-n", "1", path],
        ),
        (
            "duplicates-min-size",
            vec!["duplicates", "-A", "--min-size", "1kB", path],
        ),
    ] {
        settings(&args, &[(&root, "[ROOT]")]).bind(|| {
            insta::assert_snapshot!(name, run_with(&args, &[], &[(&root, "[ROOT]")]));
        });
    }
}

#[test]
fn history() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let line = |at: u64, size: u64, files: u64, media: u64| {
        format!(
            r#"{{"at":{{"secs_since_epoch":{at},"nanos_since_epoch":0}},"root":{},"apparent":false,"size":{size},"files":{files},"directories":2,"top":[{{"name":"media","size":{media}}},{{"name":"src","size":400000}}]}}"#,
            serde_json::to_string(&root).unwrap()
        )
    };
    std::fs::create_dir_all(home.path().join("data")).unwrap();
    std::fs::write(
        home.path().join("data/history.jsonl"),
        [
            line(1_700_000_000, 1_000_000, 10, 600_000),
            line(1_700_600_000, 1_500_000, 12, 1_100_000),
            line(1_701_200_000, 1_400_000, 11, 1_000_000),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    let path = root.to_str().unwrap();
    for (name, args) in [
        ("history", vec!["history", path]),
        ("history-limit", vec!["history", "-n", "2", path]),
        ("history-all", vec!["history", "--all"]),
        ("history-json", vec!["history", "-f", "json", path]),
    ] {
        settings(&args, &[(&root, "[ROOT]")]).bind(|| {
            let shown = run_with(
                &args,
                &[("GRAVITYFILE_HOME", home.path())],
                &[(&root, "[ROOT]")],
            );
            insta::assert_snapshot!(name, shown);
        });
    }
}
