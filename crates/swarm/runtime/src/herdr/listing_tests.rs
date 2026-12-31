//! What a terminal listing comes to when `hc` can, or cannot, describe a terminal it lists.

use std::fs;
use std::path::Path;
use std::time::Duration;

use egregore_contracts::HarnessLauncher as _;
use egregore_test_support::{temp_socket_dir, write_executable};

use super::HerdrAdapter;

/// Returns an adapter over a fake `hc` that lists terminal `t9` and runs `get` when asked for its details.
fn adapter(dir: &Path, get: &str) -> HerdrAdapter {
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  ls) echo '{{"terminals":[{{"address":"t9","name":"fxbg","cwd":"/wt","state":"live","status":"working"}}]}}' ;;
  get) {get} ;;
esac
"#
    );
    let hc = dir.join("hc");
    write_executable(&hc, &script).expect("fake hc");
    HerdrAdapter::with_bin(hc.display().to_string(), Duration::from_millis(200), Duration::from_millis(10))
}

#[test]
fn a_listing_fails_when_a_terminal_cannot_be_read_and_leaves_out_one_that_closed() {
    // Setup
    let dir = temp_socket_dir("terminal-listing");
    let closed = r#"echo '{"error":{"kind":"not_found","message":"no terminal"}}' >&2; exit 3"#;
    let open = r#"echo '{"address":"t9","status":{"state":"working"},"created_ms":7000,"status_ms":9000}'"#;

    // Execute
    let unreadable = adapter(&dir, "echo 'herdr is restarting' >&2; exit 1").list_terminals();
    let after_closing = adapter(&dir, closed).list_terminals().expect("lists");
    let listed = adapter(&dir, open).list_terminals().expect("lists");

    // Assert
    assert!(unreadable.is_err_and(|err| err.to_string().contains("herdr is restarting")));
    assert_eq!(after_closing, []);
    let times: Vec<_> = listed
        .iter()
        .map(|terminal| (terminal.activity.started_at_epoch_secs, terminal.activity.status_since_epoch_secs))
        .collect();
    assert_eq!(times, [(Some(7), Some(9))]);
    drop(fs::remove_dir_all(&dir));
}
