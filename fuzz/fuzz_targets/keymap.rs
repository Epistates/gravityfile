//! Key notation and `keymap.toml` are typed by users: any text either parses
//! or is rejected with a message, and whatever ends up bound can be looked up
//! again and listed in the help.
#![no_main]

use gravityfile_tui::fuzzing;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &str| {
    let _ = fuzzing::parse_key(input);
    // The first line as a key, as a `keymap.toml` entry would spell it.
    if let Some((first, _)) = input.split_once('\n') {
        let _ = fuzzing::parse_key(first);
    }
    let _ = fuzzing::apply_keymap(input);
});
