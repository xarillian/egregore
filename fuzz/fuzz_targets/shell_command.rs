//! Fuzzes the secret guard's reading of the shell commands agents run.

#![no_main]

use std::hint::black_box;

use egregore_harness_core::shell_quote;
use egregore_harness_env::secret_guard::{ShellVerdict, check_shell_command};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|command: &str| {
    black_box(check_shell_command(command, Some("forge.example.com")));

    let quoted = check_shell_command(&format!("echo {}", shell_quote(command)), None);
    assert!(matches!(quoted, ShellVerdict::Scan { .. }), "a quoted command is only text: {quoted:?}");
});
