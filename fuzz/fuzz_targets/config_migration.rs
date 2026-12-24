//! Fuzzes the config migration.

#![no_main]

use egregore_config::migration::{ConfigFile, ConfigText, Migration, migrate};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    for file in [ConfigFile::Machine, ConfigFile::Manifest] {
        if let Some(first) = migrated(file, text) {
            let second = migrated(file, &first.text).expect("a migrated config migrates again");
            assert_eq!(second.text, first.text);
            assert!(second.changes.is_empty(), "the second migration still reports {:?}", second.changes);
        }
    }
});

fn migrated(file: ConfigFile, text: &str) -> Option<Migration> {
    migrate(&[ConfigText { file, name: "the file", text }], &[]).ok()?.pop()
}
