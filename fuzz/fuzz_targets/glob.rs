//! `--exclude` patterns come straight from the command line and from saved
//! scan configurations: any pattern either compiles or is rejected whole, and
//! a compiled set agrees with the configuration that holds it.
#![no_main]

use gravityfile_core::ScanConfig;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &str| {
    // The last line is the name to match; every line before it is a pattern.
    let (patterns, name) = input.rsplit_once('\n').unwrap_or(("", input));
    let patterns: Vec<String> = if patterns.is_empty() && !input.contains('\n') {
        Vec::new()
    } else {
        patterns.split('\n').map(str::to_owned).collect()
    };
    let compiled = ScanConfig::build_ignore_globset(&patterns);
    let mut config = ScanConfig::new(".");
    config.ignore_patterns = patterns.clone();
    match (&compiled, config.should_ignore(name)) {
        (Ok(Some(set)), Ok(ignored)) => assert_eq!(set.is_match(name), ignored),
        (Ok(None), Ok(ignored)) => assert!(!ignored && patterns.is_empty()),
        (Err(_), Err(_)) => {}
        (compiled, matched) => panic!("{compiled:?} but {matched:?}"),
    }
    assert_eq!(compiled.is_ok(), config.validate().is_ok());
    // Compiling again, and caching the result, changes nothing.
    if config.compile_patterns().is_ok() {
        assert!(compiled.is_ok());
    }
});
