//! Points the operator at new board threads outside the window. A thread that waits on the operator focuses or
//! peeks the aeon terminal in Herdr.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use egregore_divining_bridge::{HerdrBridge, HerdrFocusAction};
use egregore_divining_domain::{ThreadFilter, ThreadSummary};
use egregore_divining_server::StoreHandle;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::notify::{HerdrNotifyAction, NotifyConfig};
use tokio::sync::oneshot;

use crate::live_machine::Live;
use crate::served_log::ServedLog;
use crate::wiring::now_epoch_secs;

/// How often the bridge looks for new threads that wait on the operator.
const BRIDGE_EVERY: Duration = Duration::from_secs(60);
/// The `bridge_cursors` key holding the creation time the last announcement reached.
const ANNOUNCED: (&str, &str) = ("operator", "announced");

/// The Herdr channel `[notify.herdr]` turns on.
pub(crate) struct OperatorBridge {
    herdr: HerdrBridge,
}

impl OperatorBridge {
    /// Builds the Herdr channel, or returns `None` when `[notify.herdr]` is not set.
    pub(crate) fn from_config(notify: Option<&NotifyConfig>) -> Option<Self> {
        let action = match notify?.herdr.as_ref()?.action {
            HerdrNotifyAction::Focus => HerdrFocusAction::Focus,
            HerdrNotifyAction::Peek => HerdrFocusAction::Peek,
        };
        Some(Self { herdr: HerdrBridge::new(action) })
    }

    /// Points Herdr at the aeon terminal when an open thread with an unanswered attachment was created since the last
    /// pass. The first pass only records the time, so a board migrated from decisions does not flood the operator.
    async fn pass(&self, store: &StoreHandle, now: u64) -> Result<()> {
        let (bridge, channel) = ANNOUNCED;
        let Some(since) = store.bridge_cursor(bridge.to_owned(), channel.to_owned()).await? else {
            return store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), now.to_string()).await;
        };
        let since = since.parse::<u64>().map_err(|err| Error::Validation(format!("announce cursor {since}: {err}")))?;
        let waiting = waiting_since(store.list_threads(None, ThreadFilter::OpenOnly).await?, since);
        let nudged = if waiting.is_empty() { Ok(()) } else { self.herdr.notify_operator() };
        store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), now.to_string()).await?;
        // Report a failed focus once. Holding the cursor for it would focus the pane for the same threads every pass.
        nudged
    }
}

/// Returns the threads with an unanswered attachment created at or after `since`. The bound is inclusive because a
/// thread can land in the same second as the previous pass, after it listed the board.
fn waiting_since(threads: Vec<ThreadSummary>, since: u64) -> Vec<ThreadSummary> {
    threads.into_iter().filter(|thread| thread.unresolved_attachments > 0 && thread.created_at >= since).collect()
}

/// Moves the cursor to `now`, so no pass announces a thread of before.
async fn pass_over_waiting(store: &StoreHandle, now: u64) -> Result<()> {
    let (bridge, channel) = ANNOUNCED;
    store.set_bridge_cursor(bridge.to_owned(), channel.to_owned(), now.to_string()).await
}

/// Runs one pass of the channel in force, or leaves the cursor where it is without one.
async fn round(bridge: &Live<Option<OperatorBridge>>, store: &StoreHandle, now: u64) -> Result<()> {
    match bridge.current().as_ref() {
        Some(bridge) => bridge.pass(store, now).await,
        None => Ok(()),
    }
}

/// The bridge's own thread. `hc` and `egregore-ui` block, so they stay off the RPC `LocalSet`.
pub(crate) struct BridgeThread {
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl BridgeThread {
    /// Starts the bridge, which works through the channel `bridge` holds at each round and rests while it holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the thread cannot start.
    pub(crate) fn start(bridge: Live<Option<OperatorBridge>>, store: StoreHandle, log: Arc<ServedLog>) -> Result<Self> {
        let (stop, mut stopped) = oneshot::channel::<()>();
        let join = thread::Builder::new()
            .name("operator-bridge".to_owned())
            .spawn(move || {
                let report = |call: &'static str, error: &Error| {
                    // A log that cannot record has nowhere left to report to.
                    drop(log.record(&DaemonEvent::CallFailed { repo: None, call, error }));
                };
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(err) => return report("start the operator bridge", &Error::Io(err)),
                };
                runtime.block_on(async {
                    // The window opens on Home, which shows the aeon and the Inbox, so what came in while the daemon was
                    // off does not take the window off it.
                    if let Err(err) = pass_over_waiting(&store, now_epoch_secs()).await {
                        report("announce new board threads", &err);
                    }
                    let mut tick = tokio::time::interval(BRIDGE_EVERY);
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = &mut stopped => break,
                            _ = tick.tick() => {
                                if let Err(err) = round(&bridge, &store, now_epoch_secs()).await {
                                    report("announce new board threads", &err);
                                }
                            }
                        }
                    }
                });
            })
            .map_err(|err| Error::Config(format!("failed to spawn the operator bridge thread: {err}")))?;
        Ok(Self { stop: Some(stop), join: Some(join) })
    }
}

impl Drop for BridgeThread {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take()
            && stop.send(()).is_err()
        {
            // The thread stopped on its own.
        }
        if let Some(join) = self.join.take() {
            drop(join.join());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use egregore_contracts::ids::{BoardId, ThreadId};
    use egregore_divining_bridge::{HerdrBridge, HerdrFocusAction};
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, NewAttachment, NewThread, ParentRef, RequestedFile, ThreadStatus, ThreadSummary,
        Urgency,
    };
    use egregore_divining_server::StoreHandle;
    use egregore_divining_store::DiviningStore;
    use egregore_test_support::write_executable;

    use super::{ANNOUNCED, OperatorBridge, pass_over_waiting, round, waiting_since};
    use crate::live_machine::Live;

    fn thread(id: &str, created_at: u64, unresolved_attachments: u32) -> ThreadSummary {
        ThreadSummary {
            tags: Vec::new(),
            id: ThreadId::parse(id).expect("thread id"),
            board_id: BoardId::parse("general").expect("board id"),
            author_id: "421-ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            title: id.to_owned(),
            body: String::new(),
            status: ThreadStatus::Open,
            urgency: Urgency::Normal,
            parent_ref: None,
            created_at,
            updated_at: created_at,
            last_activity_at: created_at,
            reply_count: 0,
            unresolved_attachments,
        }
    }

    fn file_request(created_at: u64) -> NewThread {
        NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board id"),
            author_id: "421-ldthmrgp".to_owned(),
            author_role: AuthorRole::Servitor,
            title: "Edit the lockfile".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: Some(ParentRef::issue("acme/app", "#421")),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::FileRequest {
                    files: vec![RequestedFile {
                        path: "Cargo.lock".to_owned(),
                        reason: "bump ureq".to_owned(),
                        change: None,
                    }],
                    fingerprint: None,
                },
            }],
            created_at,
        }
    }

    #[test]
    fn the_herdr_channel_exists_only_when_notify_herdr_is_set() {
        // Setup
        let herdr = egregore_factory_rules::notify::NotifyConfig {
            herdr: Some(egregore_factory_rules::notify::HerdrNotifyConfig::default()),
        };
        let unset = egregore_factory_rules::notify::NotifyConfig { herdr: None };

        // Execute
        let built = [Some(&herdr), Some(&unset), None].map(|notify| OperatorBridge::from_config(notify).is_some());

        // Assert
        assert_eq!(built, [true, false, false]);
    }

    fn scratch_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-bridge-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Builds a bridge whose `egregore-ui` appends each call to the returned log and exits with `exit_code`.
    fn recording_herdr(dir: &Path, exit_code: u8) -> (OperatorBridge, PathBuf) {
        let hc = dir.join("hc");
        let app = dir.join("egregore-ui");
        let calls = dir.join("calls.log");
        write_executable(&hc, "#!/bin/sh\necho '{\"address\":\"t9\"}'\n").expect("fake hc");
        write_executable(&app, &format!("#!/bin/sh\necho \"$@\" >> {}\nexit {exit_code}\n", calls.display()))
            .expect("fake egregore-ui");
        let herdr = HerdrBridge::with_bins(
            HerdrFocusAction::Focus,
            hc.display().to_string(),
            app.display().to_string(),
            "aeon",
        );
        (OperatorBridge { herdr }, calls)
    }

    #[test]
    fn only_new_threads_that_wait_on_the_operator_are_announced() {
        // Setup
        let board = vec![
            thread("thr_old", 99, 1),
            thread("thr_same_second", 100, 1),
            thread("thr_new", 101, 1),
            thread("thr_chatter", 101, 0),
        ];

        // Execute
        let waiting = waiting_since(board, 100);

        // Assert
        let ids: Vec<&str> = waiting.iter().map(|thread| thread.id.as_str()).collect();
        assert_eq!(ids, ["thr_same_second", "thr_new"]);
    }

    #[tokio::test]
    async fn the_first_pass_marks_the_time_and_a_later_request_focuses_the_aeon() {
        // Setup
        let dir = scratch_dir("announce");
        let (bridge, calls) = recording_herdr(&dir, 0);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        store.post_thread(file_request(50)).await.expect("post before the bridge started");

        // Execute
        bridge.pass(&store, 100).await.expect("first pass");
        let focused_on_first_pass = calls.exists();
        store.post_thread(file_request(120)).await.expect("post after");
        bridge.pass(&store, 160).await.expect("second pass");
        bridge.pass(&store, 220).await.expect("third pass");

        // Assert
        assert!(!focused_on_first_pass);
        assert_eq!(fs::read_to_string(&calls).expect("calls"), "do agent.focus --terminal t9\n");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_daemon_that_starts_announces_no_thread_that_came_in_while_it_was_off() {
        // Setup
        let dir = scratch_dir("came-in-while-off");
        let (bridge, calls) = recording_herdr(&dir, 0);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        bridge.pass(&store, 100).await.expect("the last pass before the daemon ended");
        store.post_thread(file_request(120)).await.expect("post while it was off");

        // Execute
        pass_over_waiting(&store, 160).await.expect("start");
        bridge.pass(&store, 161).await.expect("first pass after the start");

        // Assert
        assert!(!calls.exists());
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_channel_turned_on_later_announces_from_the_cursor_that_stayed_put_without_one() {
        // Setup
        let dir = scratch_dir("turned-on");
        let (bridge, calls) = recording_herdr(&dir, 0);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        let live = Live::new(None);
        let cursor = || store.bridge_cursor(ANNOUNCED.0.to_owned(), ANNOUNCED.1.to_owned());

        // Execute
        round(&live, &store, 100).await.expect("round without a channel");
        let without = cursor().await.expect("cursor");
        live.replace(Some(bridge));
        round(&live, &store, 160).await.expect("first round with one");
        store.post_thread(file_request(180)).await.expect("post");
        round(&live, &store, 220).await.expect("second round with one");

        // Assert
        assert_eq!(without, None);
        assert_eq!(cursor().await.expect("cursor").as_deref(), Some("220"));
        assert_eq!(fs::read_to_string(&calls).expect("calls"), "do agent.focus --terminal t9\n");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_failed_focus_is_reported_once_and_not_retried_for_the_same_threads() {
        // Setup
        let dir = scratch_dir("focus-fails");
        let (bridge, calls) = recording_herdr(&dir, 1);
        let store = StoreHandle::spawn(DiviningStore::open_in_memory().expect("store"));
        bridge.pass(&store, 100).await.expect("first pass");
        store.post_thread(file_request(120)).await.expect("post");

        // Execute
        let failed = [bridge.pass(&store, 160).await.is_err(), bridge.pass(&store, 220).await.is_err()];

        // Assert
        assert_eq!(failed, [true, false]);
        assert_eq!(fs::read_to_string(&calls).expect("calls").lines().count(), 1, "the focus ran once");
        drop(fs::remove_dir_all(&dir));
    }
}
