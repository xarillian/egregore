//! Fuzzes the config writer: a write that succeeds changes the key it names and no other.

#![no_main]

use egregore_config::edit::{Step, with_value};
use egregore_config::migration::ConfigFile;
use libfuzzer_sys::fuzz_target;

const KEY: &str = "poll_interval_secs";

fuzz_target!(|text: &str| {
    let steps = [Step::Key(KEY.to_owned())];
    let Ok(changed) = with_value(ConfigFile::Machine, text, &steps, Some(61.into())) else { return };
    let mut before: toml::Table = toml::from_str(text).expect("the writer read it");
    let mut after: toml::Table = toml::from_str(&changed).expect("the writer wrote it");
    assert_eq!(after.remove(KEY), Some(toml::Value::Integer(61)));
    before.remove(KEY);
    assert_eq!(before, after);
});
