//! Lets a test have the readers read now, where it would otherwise wait for [`super::READ_EVERY`] to pass.
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::watch;

/// The number of the last round that a test asked for.
static WANTED: LazyLock<watch::Sender<usize>> = LazyLock::new(|| watch::Sender::new(0));
static ROUNDS: Mutex<BTreeMap<&str, Rounds>> = Mutex::new(BTreeMap::new());

/// How far one reader is, in numbers of [`WANTED`].
#[derive(Default)]
struct Rounds {
    begun: usize,
    ended: usize,
}

/// Waits between two rounds of the reader of `service`, for less than `wait` when a test asks for a round.
pub(super) async fn rest(service: &'static str, wait: Duration) {
    let begun = {
        let mut rounds = ROUNDS.lock().unwrap();
        let own = rounds.entry(service).or_default();
        own.ended = own.begun;
        own.begun
    };
    let mut wanted = WANTED.subscribe();
    // Without a round to begin, the reader reads again once the time is over.
    drop(tokio::time::timeout(wait, wanted.wait_for(|wanted| *wanted > begun)).await);
    ROUNDS.lock().unwrap().entry(service).or_default().begun = *WANTED.borrow();
}

/// Has every reader begin a round now, and returns its number for [`ended`].
pub(crate) fn begin() -> usize {
    WANTED.send_modify(|wanted| *wanted += 1);
    *WANTED.borrow()
}

/// Returns whether every reader has ended `round`. The reader of `swarm` counts once a mod has read from it.
pub(crate) fn ended(round: usize) -> bool {
    let rounds = ROUNDS.lock().unwrap();
    ["divining", "factory"].iter().all(|service| rounds.contains_key(service))
        && rounds.values().all(|reader| reader.ended >= round)
}
