//! A plugin's `plugin.toml` is written by third parties: any text either
//! parses or is rejected, and what parses turns into a sandbox without
//! panicking.
#![no_main]

use gravityfile_plugin::PluginMetadata;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &str| {
    let Ok(manifest) = toml::from_str::<PluginMetadata>(input) else {
        return;
    };
    let roots = [std::path::PathBuf::from("/scanned")];
    manifest.permissions.to_sandbox(&roots, 1_000, 1 << 20);
    let _ = toml::to_string(&manifest);
});
