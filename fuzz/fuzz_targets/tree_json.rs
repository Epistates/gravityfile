//! The JSON `grav export` writes: whatever tree loads encodes to a valid JSON
//! document that loads back to the same totals.
#![no_main]

use gravityfile_scan::snapshot::{ImportOptions, read_from};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let options = ImportOptions {
        apparent: data.first().is_some_and(|byte| byte & 1 == 1),
        count_hard_links: false,
        max_entries: Some(10_000),
    };
    let Ok(tree) = read_from(data, &options) else {
        return;
    };
    let mut encoded = Vec::new();
    gravityfile::export_json(&tree, &mut encoded).expect("writing to memory succeeds");
    serde_json::from_slice::<serde_json::Value>(&encoded).expect("the encoding is valid JSON");
    let again = read_from(encoded.as_slice(), &options).expect("our own export reads back");
    assert_eq!(again.total_size(), tree.total_size());
    assert_eq!(again.total_files(), tree.total_files());
    assert_eq!(again.total_dirs(), tree.total_dirs());
});
