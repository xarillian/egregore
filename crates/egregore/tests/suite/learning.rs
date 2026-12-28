//! A running `egregore daemon run` learns feed weights from the attention log on its own, at most once a day.

use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::processes::{Daemon, PATIENCE, wait_until};
use egregore_contracts::rank_weights::RankWeights;
use egregore_divining_domain::{EngagementKind, NewEngagementEvent};
use egregore_divining_store::DiviningStore;

/// Records enough opened threads for one learning step.
fn record_opens(store: &DiviningStore) -> Result<(), Box<dyn Error>> {
    let opened = NewEngagementEvent {
        kind: EngagementKind::ThreadOpened,
        thread_id: None,
        board_id: None,
        dwell_ms: 0,
        metadata_json: "{}".to_owned(),
        created_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };
    store.record_engagement(&vec![opened; 5])?;
    Ok(())
}

#[test]
fn the_daemon_learns_at_startup_and_takes_no_other_step_when_restarted_the_same_day() -> Result<(), Box<dyn Error>> {
    // Setup
    let mut daemon = Daemon::new("learning")?;
    let store = DiviningStore::open(&daemon.database())?;
    record_opens(&store)?;

    // Execute
    daemon.start("")?;
    let learned = wait_until(PATIENCE, || store.active_weights().is_ok_and(|active| active.activated_at > 0));
    let first = store.active_weights()?;
    let stopped = daemon.terminate()?;
    record_opens(&store)?;
    daemon.start("")?;
    // The restarted daemon checks as it starts, so a few passes leave it time to.
    daemon.wait_for_listings(daemon.listings() + 3)?;

    // Assert
    assert!(learned, "the daemon applied no weights");
    assert!(first.weights.open_boost > RankWeights::default().open_boost);
    assert!(stopped, "SIGTERM ends the daemon cleanly");
    assert_eq!(store.active_weights()?, first);
    Ok(())
}
