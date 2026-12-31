//! Changes the polling state so that the operator can undo it. Pause and Stop apply at once, and Play when the undo time
//! ends. A daemon that ends drops a Play that waits.

use std::time::Duration;

use egregore_contracts::error::Result;
use egregore_contracts::time::UndoTime;
use egregore_contracts::{DaemonPollingState, PollingUndo};

use crate::handle::SwarmHandle;

/// Changes the polling state to `to`, and returns the id that undoes it. Returns `None` when `to` is already in force or
/// a Play already waits. It runs on a `LocalSet`, whose task ends the undo time.
pub(crate) fn change(handle: &SwarmHandle, to: DaemonPollingState) -> Result<Option<u64>> {
    // Report first here and below: when the report fails, the state stays as it was, and the operator can try again.
    if to != DaemonPollingState::Polling && to != handle.state.polling_state()? {
        handle.report_polling(to, (handle.now_epoch_secs)())?;
    }
    let undo_time = (handle.undo_time)();
    let undo = UndoTime::starting_now(undo_time);
    let Some(change) = handle.state.change_polling(to, undo.until_ms(), undo.length_ms)? else {
        return Ok(None);
    };
    start_timer(handle.clone(), change.id, undo_time);
    Ok(Some(change.id))
}

/// Undoes the change `id`. Returns the epoch second since when asked agents have to be told to continue, or `None` when
/// the undo leaves no agent waiting: back in Play, the daemon's next pass tells them.
pub(crate) fn undo(handle: &SwarmHandle, id: u64) -> Result<Option<u64>> {
    if let Some(applied) = pending(handle, id)?.filter(|change| !change.waits()) {
        handle.report_polling(applied.from, (handle.now_epoch_secs)())?;
    }
    let undone = handle.state.undo_polling(id)?;
    let stop_from_pause = (undone.from, undone.to) == (DaemonPollingState::Paused, DaemonPollingState::Stopped);
    Ok(stop_from_pause.then(|| changed_at_secs(&undone)))
}

/// Returns the change `id` if it can still be undone.
fn pending(handle: &SwarmHandle, id: u64) -> Result<Option<PollingUndo>> {
    let (_, undo) = handle.state.polling_undo()?;
    Ok(undo.filter(|undo| undo.id == id))
}

/// Tells each agent with an open stop request from `asked_since` or later to continue, on the blocking pool, unless the
/// operator paused its issue. It logs each failure, since the undo is done and its caller does not wait for the messages.
pub(crate) fn start_resuming(handle: SwarmHandle, asked_since: u64) {
    drop(tokio::task::spawn_blocking(move || {
        if let Err(error) = resume_agents_asked_since(&handle, asked_since) {
            (handle.log_failure)("resume agents", &error);
        }
    }));
}

fn resume_agents_asked_since(handle: &SwarmHandle, asked_since: u64) -> Result<()> {
    let Some(resume) = &handle.resume_agent else {
        return Ok(());
    };
    for request in (handle.stop_requests)()? {
        // A new Stop keeps the agents that this loop has not reached.
        if handle.state.polling_state()? == DaemonPollingState::Stopped {
            return Ok(());
        }
        if request.is_open()
            && request.asked_at >= asked_since
            && !(handle.is_paused_agent)(&request)?
            && let Err(error) = resume(&request.terminal)
        {
            (handle.log_failure)("resume agent", &error);
        }
    }
    Ok(())
}

fn start_timer(handle: SwarmHandle, id: u64, undo_time: Duration) {
    drop(tokio::task::spawn_local(async move {
        tokio::time::sleep(undo_time).await;
        if let Err(error) = end_undo_time(&handle, id) {
            (handle.log_failure)("start polling", &error);
        }
    }));
}

fn end_undo_time(handle: &SwarmHandle, id: u64) -> Result<()> {
    if let Some(play) = pending(handle, id)?.filter(PollingUndo::waits)
        && let Err(error) = handle.report_polling(play.to, (handle.now_epoch_secs)())
    {
        // Drop the Play, so that the operator can press it again.
        handle.state.set_polling_state(play.from)?;
        return Err(error);
    }
    handle.state.end_polling_undo(id)
}

const fn changed_at_secs(change: &PollingUndo) -> u64 {
    UndoTime::ending_at(change.undo_until_ms, change.undo_ms).from_secs()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use egregore_client::{
        rpc_change_polling, rpc_polling_state, rpc_polling_undo, rpc_set_polling_state, rpc_undo_polling,
    };
    use egregore_contracts::swarm_capnp as sc;
    use egregore_contracts::time::now_ms;
    use egregore_contracts::{DaemonPollingState, Error, PollingUndo, StopRequest};
    use egregore_ipc::rpc::connect_uds;
    use egregore_swarm_core::InMemorySwarmState;
    use egregore_test_support::temp_socket_dir;
    use tokio::task::LocalSet;

    use crate::{SwarmHandle, spawn_swarm_uds_server};

    const POLLING: DaemonPollingState = DaemonPollingState::Polling;
    const PAUSED: DaemonPollingState = DaemonPollingState::Paused;
    const STOPPED: DaemonPollingState = DaemonPollingState::Stopped;

    /// Long enough to read the state before it ends, however busy the machine is.
    const UNDO_TIME: Duration = Duration::from_millis(700);
    const NEVER: Duration = Duration::from_secs(3600);

    /// What the daemon's callbacks heard, in order.
    #[derive(Default)]
    struct Heard {
        states: Vec<DaemonPollingState>,
        resumed: Vec<String>,
        failures: Vec<String>,
    }

    fn poisoned<T>(_: T) -> Error {
        Error::Ipc("heard poisoned".to_owned())
    }

    /// Returns a daemon in `start` that holds `requests`. The agent `t-deaf` takes no message.
    fn daemon(
        start: DaemonPollingState,
        undo_time: Duration,
        requests: Vec<StopRequest>,
    ) -> (SwarmHandle, Arc<Mutex<Heard>>) {
        let heard = Arc::new(Mutex::new(Heard::default()));
        let (states, resumed, failures) = (Arc::clone(&heard), Arc::clone(&heard), Arc::clone(&heard));
        let state = InMemorySwarmState::new();
        state.set_polling_state(start).expect("start");
        let handle = SwarmHandle {
            state,
            on_polling_change: Some(Arc::new(move |state, _| {
                states.lock().map_err(poisoned)?.states.push(state);
                Ok(())
            })),
            stop_requests: Arc::new(move || Ok(requests.clone())),
            resume_agent: Some(Arc::new(move |agent| {
                resumed.lock().map_err(poisoned)?.resumed.push(agent.to_owned());
                if agent == "t-deaf" { Err(Error::Config("takes no input".to_owned())) } else { Ok(()) }
            })),
            undo_time: Arc::new(move || undo_time),
            log_failure: Arc::new(move |call, error| {
                failures.lock().expect("heard").failures.push(format!("{call}: {error}"));
            }),
            ..SwarmHandle::idle()
        };
        (handle, heard)
    }

    /// Serves `handle` on a socket, and returns what `drive` does with a client of it.
    async fn served<T>(handle: SwarmHandle, drive: impl AsyncFnOnce(sc::swarm_service::Client) -> T) -> T {
        let dir = temp_socket_dir("polling");
        let socket = dir.join("swarm.sock");
        let driven = LocalSet::new()
            .run_until(async {
                let server = spawn_swarm_uds_server(&socket, handle).expect("server");
                let (service, task) = connect_uds::<sc::swarm_service::Client>(&socket).await.expect("connect");
                let driven = drive(service).await;
                task.abort();
                drop(task.await);
                server.shutdown().await;
                driven
            })
            .await;
        drop(std::fs::remove_dir_all(&dir));
        driven
    }

    async fn after(undo_time: Duration) {
        tokio::time::sleep(undo_time + Duration::from_millis(400)).await;
    }

    #[tokio::test]
    async fn pause_and_stop_are_in_force_when_the_call_returns_and_undo_restores_the_state_before() {
        for (from, to) in [(POLLING, PAUSED), (POLLING, STOPPED), (PAUSED, STOPPED), (STOPPED, PAUSED)] {
            // Setup
            let (handle, heard) = daemon(from, NEVER, Vec::new());

            // Execute
            let (changed, undo, undone, left) = served(handle, async |service| {
                let id = rpc_change_polling(&service, to).await.expect("change").expect("changed");
                let changed = rpc_polling_state(&service).await.expect("changed state");
                let undo = rpc_polling_undo(&service).await.expect("undo").1.expect("found");
                rpc_undo_polling(&service, id).await.expect("undo");
                let undone = rpc_polling_state(&service).await.expect("undone state");
                (changed, undo, undone, rpc_polling_undo(&service).await.expect("left").1)
            })
            .await;

            // Assert
            assert_eq!((changed, undone, left), (to, from, None));
            assert_eq!((undo.from, undo.to, undo.undo_ms), (from, to, 3_600_000));
            assert_eq!(heard.lock().expect("heard").states, [to, from]);
        }
    }

    #[tokio::test]
    async fn play_is_in_force_only_once_its_undo_time_ends() {
        for from in [PAUSED, STOPPED] {
            // Setup
            let (handle, heard) = daemon(from, UNDO_TIME, Vec::new());

            // Execute
            let (waiting, undo, played, left) = served(handle, async |service| {
                rpc_change_polling(&service, POLLING).await.expect("play").expect("changed");
                let waiting = rpc_polling_state(&service).await.expect("waiting");
                let undo = rpc_polling_undo(&service).await.expect("undo").1.expect("found");
                after(UNDO_TIME).await;
                let played = rpc_polling_state(&service).await.expect("played");
                (waiting, undo, played, rpc_polling_undo(&service).await.expect("left").1)
            })
            .await;

            // Assert
            assert_eq!((waiting, played, left), (from, POLLING, None));
            assert_eq!((undo.from, undo.to), (from, POLLING));
            assert_eq!(heard.lock().expect("heard").states, [POLLING]);
        }
    }

    #[tokio::test]
    async fn a_play_that_is_undone_or_overtaken_never_applies() {
        // Setup
        let (undone, undone_heard) = daemon(PAUSED, UNDO_TIME, Vec::new());
        let (overtaken, overtaken_heard) = daemon(PAUSED, UNDO_TIME, Vec::new());

        // Execute
        let undone_state = served(undone, async |service| {
            let id = rpc_change_polling(&service, POLLING).await.expect("play").expect("changed");
            rpc_undo_polling(&service, id).await.expect("undo");
            after(UNDO_TIME).await;
            rpc_polling_state(&service).await.expect("state")
        })
        .await;
        let overtaken_state = served(overtaken, async |service| {
            rpc_change_polling(&service, POLLING).await.expect("play").expect("changed");
            rpc_set_polling_state(&service, STOPPED, 100).await.expect("stop");
            after(UNDO_TIME).await;
            rpc_polling_state(&service).await.expect("state")
        })
        .await;

        // Assert
        assert_eq!((undone_state, overtaken_state), (PAUSED, STOPPED));
        assert_eq!(undone_heard.lock().expect("heard").states, []);
        assert_eq!(overtaken_heard.lock().expect("heard").states, [STOPPED]);
    }

    #[tokio::test]
    async fn an_undo_with_an_old_id_or_after_the_undo_time_says_that_it_is_too_late() {
        // Setup
        let (handle, _heard) = daemon(POLLING, UNDO_TIME, Vec::new());

        // Execute
        let (old, late, state) = served(handle, async |service| {
            let pause = rpc_change_polling(&service, PAUSED).await.expect("pause").expect("changed");
            let stop = rpc_change_polling(&service, STOPPED).await.expect("stop").expect("changed");
            let old = rpc_undo_polling(&service, pause).await;
            after(UNDO_TIME).await;
            let late = rpc_undo_polling(&service, stop).await;
            (old, late, rpc_polling_state(&service).await.expect("state"))
        })
        .await;

        // Assert
        for refused in [old, late] {
            assert!(refused.expect_err("too late").to_string().contains("This can no longer be undone."));
        }
        assert_eq!(state, STOPPED);
    }

    #[tokio::test]
    async fn undoing_a_stop_from_pause_resumes_only_the_agents_that_this_stop_asked() {
        // Setup
        let request = |terminal: &str, asked_at, resumed_at| StopRequest {
            terminal: terminal.to_owned(),
            agent: terminal.to_owned(),
            asked_at,
            resumed_at,
        };
        let now = now_ms() / 1_000;
        let asked = now + 60;
        let requests = vec![
            request("t-earlier", now - 60, None),
            request("t-deaf", asked, None),
            request("t-asked", asked, None),
            request("t-resumed", asked, Some(asked)),
        ];
        let (from_pause, paused_heard) = daemon(PAUSED, NEVER, requests.clone());
        let (from_play, played_heard) = daemon(POLLING, NEVER, requests);
        let stop_and_undo = async |service: sc::swarm_service::Client| {
            let id = rpc_change_polling(&service, STOPPED).await.expect("stop").expect("changed");
            rpc_undo_polling(&service, id).await.expect("undo");
        };

        // Execute
        served(from_pause, stop_and_undo).await;
        after(Duration::ZERO).await;
        served(from_play, stop_and_undo).await;

        // Assert
        let paused = paused_heard.lock().expect("heard");
        assert_eq!(paused.resumed, ["t-deaf", "t-asked"]);
        assert_eq!(paused.failures, ["resume agent: Configuration error: takes no input"]);
        assert_eq!(played_heard.lock().expect("heard").resumed, Vec::<String>::new());
    }

    #[tokio::test]
    async fn undoing_a_stop_leaves_the_agents_of_a_paused_issue_stopped() {
        // Setup
        let request = |terminal: &str| StopRequest {
            terminal: terminal.to_owned(),
            agent: terminal.to_owned(),
            asked_at: now_ms() / 1_000 + 60,
            resumed_at: None,
        };
        let (handle, heard) = daemon(PAUSED, NEVER, vec![request("t-paused"), request("t-asked")]);
        let handle = SwarmHandle { is_paused_agent: Arc::new(|request| Ok(request.terminal == "t-paused")), ..handle };

        // Execute
        served(handle, async |service| {
            let id = rpc_change_polling(&service, STOPPED).await.expect("stop").expect("changed");
            rpc_undo_polling(&service, id).await.expect("undo");
        })
        .await;
        after(Duration::ZERO).await;

        // Assert
        assert_eq!(heard.lock().expect("heard").resumed, ["t-asked"]);
    }

    #[tokio::test]
    async fn a_play_that_cannot_be_stored_when_its_time_ends_is_logged() {
        // Setup
        let (mut handle, heard) = daemon(PAUSED, UNDO_TIME, Vec::new());
        handle.on_polling_change = Some(Arc::new(|_, _| Err(Error::Config("the ledger is locked".to_owned()))));

        // Execute
        let left = served(handle, async |service| {
            rpc_change_polling(&service, POLLING).await.expect("play");
            after(UNDO_TIME).await;
            rpc_polling_undo(&service).await.expect("left")
        })
        .await;

        // Assert
        assert_eq!(left, (PAUSED, None));
        assert_eq!(heard.lock().expect("heard").failures, ["start polling: Configuration error: the ledger is locked"]);
    }

    #[tokio::test]
    async fn a_change_or_undo_that_cannot_be_stored_leaves_the_state_as_it_was_and_succeeds_when_tried_again() {
        // Setup
        let (mut handle, _) = daemon(POLLING, NEVER, Vec::new());
        let locked = Arc::new(AtomicBool::new(true));
        let ledger = Arc::clone(&locked);
        handle.on_polling_change = Some(Arc::new(move |_, _| {
            if ledger.load(Relaxed) { Err(Error::Config("the ledger is locked".to_owned())) } else { Ok(()) }
        }));

        // Execute
        let states = served(handle, async |service| {
            rpc_change_polling(&service, PAUSED).await.expect_err("locked");
            let refused = rpc_polling_undo(&service).await.expect("refused");
            locked.store(false, Relaxed);
            let id = rpc_change_polling(&service, PAUSED).await.expect("pause").expect("changed");
            locked.store(true, Relaxed);
            rpc_undo_polling(&service, id).await.expect_err("locked");
            let kept = rpc_polling_state(&service).await.expect("kept");
            locked.store(false, Relaxed);
            rpc_undo_polling(&service, id).await.expect("undo");
            (refused, kept, rpc_polling_state(&service).await.expect("undone"))
        })
        .await;

        // Assert
        assert_eq!(states, ((POLLING, None), PAUSED, POLLING));
    }

    #[tokio::test]
    async fn a_stop_during_the_messages_of_an_undo_keeps_the_agents_that_were_not_told_yet() {
        // Setup
        let asked = now_ms() / 1_000 + 60;
        let request = |terminal: &str| StopRequest {
            terminal: terminal.to_owned(),
            agent: terminal.to_owned(),
            asked_at: asked,
            resumed_at: None,
        };
        let (mut handle, _) = daemon(PAUSED, NEVER, vec![request("t-1"), request("t-2")]);
        let (told, state) = (Arc::new(Mutex::new(Vec::new())), handle.state.clone());
        let hears = Arc::clone(&told);
        handle.resume_agent = Some(Arc::new(move |agent| {
            hears.lock().map_err(poisoned)?.push(agent.to_owned());
            state.set_polling_state(STOPPED)
        }));

        // Execute
        served(handle, async |service| {
            let id = rpc_change_polling(&service, STOPPED).await.expect("stop").expect("changed");
            rpc_undo_polling(&service, id).await.expect("undo");
            after(Duration::ZERO).await;
        })
        .await;

        // Assert
        assert_eq!(*told.lock().expect("told"), ["t-1"]);
    }

    #[tokio::test]
    async fn a_change_to_the_state_in_force_answers_that_nothing_changed() {
        // Setup
        let (handle, heard) = daemon(PAUSED, NEVER, Vec::new());

        // Execute
        let (again, left): (Option<u64>, Option<PollingUndo>) = served(handle, async |service| {
            rpc_change_polling(&service, POLLING).await.expect("play");
            let again = rpc_change_polling(&service, PAUSED).await.expect("pause");
            (again, rpc_polling_undo(&service).await.expect("left").1)
        })
        .await;

        // Assert
        assert_eq!((again, left), (None, None));
        assert_eq!(heard.lock().expect("heard").states, []);
    }
}
