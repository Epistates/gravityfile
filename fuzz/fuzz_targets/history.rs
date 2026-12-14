//! The scan history is a file that older and newer versions append to, and
//! users edit: any bytes either read or fail cleanly, and what reads is in
//! time order and filters by root consistently.
#![no_main]

use std::path::PathBuf;
use std::sync::OnceLock;

use gravityfile_core::history;
use libfuzzer_sys::fuzz_target;

fn scratch() -> &'static PathBuf {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    FILE.get_or_init(|| {
        std::env::temp_dir().join(format!("gravityfile-fuzz-history-{}.jsonl", std::process::id()))
    })
}

fuzz_target!(|data: &[u8]| {
    let file = scratch();
    std::fs::write(file, data).expect("the scratch file is writable");
    let Ok(all) = history::read(file, None) else {
        return;
    };
    assert!(all.windows(2).all(|pair| pair[0].at <= pair[1].at));
    for record in all.iter().take(4) {
        let own = history::read(file, Some(&record.root)).expect("it read a moment ago");
        assert!(!own.is_empty());
        assert!(own.iter().all(|other| other.root == record.root));
        assert!(own.len() <= all.len());
        // Comparing against earlier scans must not overflow or panic.
        for other in &own {
            record.largest_change(other);
        }
    }
});
