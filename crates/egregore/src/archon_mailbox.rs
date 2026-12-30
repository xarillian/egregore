//! Puts work on an archon's pull request into its mailbox, and closes its terminal when a new sandbox is needed.

use std::collections::BTreeSet;

use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{ArchonActivity, ArchonMailbox, Letter, PullRequestMail, RepoId};
use egregore_swarm_core::{ItemClosure, MailboxPriority, MailboxStatus, PULL_REQUEST_SOURCE, PeerRole};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};

use crate::archon_session::{WakeClaims, activity_in, close_terminal_at_rest};
use crate::live_machine::{Live, Machine};
use crate::persistent_runner::item_of_letter;

/// The archons of this machine, as a daemon pass reaches them.
pub(crate) struct MachineArchons {
    store: SwarmStore,
    machine: Live<Machine>,
    claims: WakeClaims,
}

impl MachineArchons {
    pub(crate) const fn new(store: SwarmStore, machine: Live<Machine>, claims: WakeClaims) -> Self {
        Self { store, machine, claims }
    }
}

impl ArchonMailbox for MachineArchons {
    fn queue(&self, mail: &PullRequestMail, now_epoch_secs: u64) -> Result<()> {
        let PullRequestMail { archon, repo, pr_number, event, title, body } = mail;
        // One event is recorded in the ledger after it is queued, so a crash in between queues it a second time.
        self.store
            .enqueue_item(&NewMailboxItem {
                agent_name: archon.clone(),
                source: PULL_REQUEST_SOURCE.to_owned(),
                dedupe_key: event.clone(),
                priority: MailboxPriority::Waking,
                peer_id: None,
                peer_role: Some(PeerRole::System),
                thread_id: Some(format!("{repo}#{pr_number}")),
                reply_channel: None,
                title: title.clone(),
                body: body.clone(),
                payload_json: String::new(),
                arrived_at: now_epoch_secs,
                next_eligible_at: now_epoch_secs,
            })
            .map(drop)
    }

    fn queue_letter(&self, archon: &str, letter: &Letter, now_epoch_secs: u64) -> Result<()> {
        self.store.enqueue_item(&item_of_letter(archon, letter, now_epoch_secs)).map(drop)
    }

    fn mailed_pull_requests(&self) -> Result<BTreeSet<(RepoId, u64)>> {
        // Skip an item that names no pull request. Someone queued it by hand before the source was reserved.
        Ok(self
            .store
            .open_threads_from(PULL_REQUEST_SOURCE)?
            .iter()
            .filter_map(|name| parse_pull_request(name))
            .collect())
    }

    fn activity(&self, archon: &str) -> Result<ArchonActivity> {
        let herdr = &self.machine.current().herdr;
        activity_in(&self.store, herdr, archon, herdr.live_archon_terminal(archon)?.as_ref())
    }

    fn close_terminal(&self, archon: &str) -> Result<ArchonActivity> {
        let _held = self.claims.hold()?;
        close_terminal_at_rest(&self.store, &self.machine.current().herdr, archon)
    }
}

/// Reads `owner/repo#number`, as [`MachineArchons::queue`] writes it.
fn parse_pull_request(name: &str) -> Option<(RepoId, u64)> {
    let (repo, number) = name.rsplit_once('#')?;
    Some((RepoId::parse(repo).ok()?, number.parse().ok()?))
}

/// Closes the pull request items in the batch `batch_id` of `archon`, whose turn completed. A pull request that still
/// needs work gets a new item from a later pass.
///
/// # Errors
///
/// Returns an error on SQLite failure.
pub(crate) fn close_pull_request_items(
    store: &SwarmStore,
    archon: &str,
    batch_id: &str,
    now_epoch_secs: u64,
) -> Result<()> {
    for item in store.list_items_for_batch(batch_id)? {
        if item.source == PULL_REQUEST_SOURCE && item.status == MailboxStatus::InFlight {
            drop(store.close_item(archon, &item.id, ItemClosure::Answered, "turn completed", now_epoch_secs)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::ports::{ArchonActivity, ArchonMailbox as _, Letter, PullRequestMail, RepoId};
    use egregore_swarm_core::{
        AgentLifecycle, ArchonState, MailboxPriority, PULL_REQUEST_SOURCE, PeerRole, TriggerKind, WakeSource,
    };
    use egregore_swarm_runtime::herdr::HerdrAdapter;
    use egregore_swarm_store::{NewMailboxItem, NewWakeBatch, SwarmStore};
    use egregore_test_support::git::TempRepo;
    use egregore_test_support::{TempDatabase, write_executable};

    use super::{MachineArchons, close_pull_request_items};
    use crate::archon_session::WakeClaims;
    use crate::live_machine::{Live, Machine};

    fn mail(event: &str, pr_number: u64) -> PullRequestMail {
        PullRequestMail {
            archon: "herald".to_owned(),
            repo: repo(),
            pr_number,
            event: event.to_owned(),
            title: "Your pull request".to_owned(),
            body: "CI failed.".to_owned(),
        }
    }

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    /// Returns the archons over the database at `path`, whose Herdr answers as `hc` does, and a second connection to the
    /// database that knows herald.
    fn archons_at(path: &Path, hc: &Path) -> (MachineArchons, SwarmStore) {
        let store = SwarmStore::open(path).expect("store");
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("herald"));
        let herdr = HerdrAdapter::with_bin(hc.display().to_string(), Duration::ZERO, Duration::ZERO);
        let machine = Live::new(Machine { config: DaemonConfig::parse("").expect("config"), herdr });
        (MachineArchons::new(SwarmStore::open(path).expect("store"), machine, WakeClaims::default()), store)
    }

    #[test]
    fn mail_waits_from_the_daemon_until_a_completed_turn_closes_it_and_the_same_event_never_queues_again() {
        // Setup
        let path = TempDatabase::new("mail").expect("database");
        let (archons, store) = archons_at(&path, Path::new("/bin/false"));

        // Execute
        archons.queue(&mail("sha-1", 7), 200).expect("queue");
        archons.queue(&mail("sha-1", 7), 210).expect("queue again");
        archons.queue(&mail("sha-1 of 8", 8), 210).expect("queue another");
        let pending = store.list_pending_items("herald").expect("pending");
        let batch = store
            .start_batch(&NewWakeBatch {
                agent_name: "herald".to_owned(),
                trigger_kind: TriggerKind::Mailbox,
                source: WakeSource::OtherAgent,
                fired_at: 250,
                attempt: 1,
            })
            .expect("batch");
        let claimed: Vec<String> = pending
            .iter()
            .filter(|item| item.thread_id.as_deref() == Some("acme/app#7"))
            .map(|item| item.id.clone())
            .collect();
        assert_eq!(store.claim_items_for_batch(&claimed, &batch.batch_id).expect("claim"), 1);
        let in_flight = archons.mailed_pull_requests().expect("mailed");
        close_pull_request_items(&store, "herald", &batch.batch_id, 300).expect("close");
        let after_turn = archons.mailed_pull_requests().expect("mailed");
        archons.queue(&mail("sha-1", 7), 310).expect("queue known");

        // Assert
        assert_eq!(pending.len(), 2, "{pending:?}");
        assert!(pending.iter().all(|item| item.peer_role == Some(PeerRole::System)));
        assert_eq!(in_flight, BTreeSet::from([(repo(), 7), (repo(), 8)]));
        assert_eq!(after_turn, BTreeSet::from([(repo(), 8)]));
        assert_eq!(archons.mailed_pull_requests().expect("mailed"), after_turn);
    }

    #[test]
    fn a_letter_wakes_the_archon_once_and_is_no_unfinished_work_on_a_pull_request() {
        // Setup
        let path = TempDatabase::new("letter").expect("database");
        let (archons, store) = archons_at(&path, Path::new("/bin/false"));
        let letter = Letter {
            id: "event 4".to_owned(),
            subject: "thr-1".to_owned(),
            about: String::new(),
            text: "@pr-7 rebase this".to_owned(),
            addressees: BTreeSet::new(),
        };

        // Execute
        for now in [200, 210] {
            archons.queue_letter("herald", &letter, now).expect("queue");
        }
        let pending = store.list_pending_items("herald").expect("pending");

        // Assert
        assert!(matches!(pending.as_slice(), [item] if item.body == letter.text), "{pending:?}");
        assert!(pending.iter().all(|item| item.priority == MailboxPriority::Waking));
        assert_eq!(archons.mailed_pull_requests().expect("mailed"), BTreeSet::new());
    }

    #[test]
    fn an_item_that_names_no_pull_request_does_not_hide_the_others() {
        // Setup
        let path = TempDatabase::new("unreadable").expect("database");
        let (archons, store) = archons_at(&path, Path::new("/bin/false"));
        archons.queue(&mail("sha-1", 7), 200).expect("queue");
        let by_hand = NewMailboxItem {
            agent_name: "herald".to_owned(),
            source: PULL_REQUEST_SOURCE.to_owned(),
            dedupe_key: "x".to_owned(),
            priority: MailboxPriority::Waking,
            peer_id: None,
            peer_role: None,
            thread_id: Some("review-7".to_owned()),
            reply_channel: None,
            title: String::new(),
            body: "look at this".to_owned(),
            payload_json: String::new(),
            arrived_at: 200,
            next_eligible_at: 200,
        };
        drop(store.enqueue_item(&by_hand).expect("enqueue"));

        // Execute
        let mailed = archons.mailed_pull_requests();

        // Assert
        assert_eq!(mailed.expect("mailed"), BTreeSet::from([(repo(), 7)]));
    }

    #[test]
    fn the_terminal_of_an_archon_closes_only_between_turns_and_without_a_draft_of_the_operator() {
        // Setup: the state in the store, that of the terminal, what its prompt box holds, and whether the terminal closes.
        let cases = [
            (ArchonState::Working, "done", "", false),
            (ArchonState::Sleeping, "working", "", false),
            (ArchonState::Sleeping, "done", "look at", false),
            (ArchonState::Sleeping, "done", "", true),
        ];
        for (in_store, in_terminal, typed, closes) in cases {
            let dir = TempRepo::new("archon-terminal").expect("dir");
            let hc = dir.path.join("hc");
            let script = format!(
                r#"#!/bin/sh
case "$1" in
ls) echo '{{"terminals":[{{"address":"t1","cwd":"/","state":"live"}}]}}' ;;
get) echo '{{"address":"t1","status":{{"state":"{in_terminal}"}},"labels":{{"egregore.archon-harness":"claude"}}}}' ;;
read) printf '%s\n' '{{"text":"────\n❯ {typed}\n────"}}' ;;
kill) touch '{}' ;;
esac
"#,
                dir.path.join("closed").display()
            );
            write_executable(&hc, &script).expect("fake hc");
            let path = TempDatabase::new("close").expect("database");
            let (archons, store) = archons_at(&path, &hc);
            store.set_agent_state("herald", in_store, None, 200).expect("state");

            // Execute
            let left = archons.close_terminal("herald").expect("close");

            // Assert
            let expected = if closes { ArchonActivity::Resting } else { ArchonActivity::Occupied };
            assert_eq!((left, dir.path.join("closed").exists()), (expected, closes), "{in_terminal} {typed}");
        }
    }

    #[test]
    fn closing_the_terminal_of_an_archon_waits_for_a_wake_that_is_being_claimed_and_leaves_its_terminal_open() {
        // Setup
        let dir = TempRepo::new("claimed-terminal").expect("dir");
        let (hc, closed) = (dir.path.join("hc"), dir.path.join("closed"));
        let script =
            format!("#!/bin/sh\n[ \"$1\" = kill ] && touch '{}'\necho '{{\"terminals\":[]}}'\n", closed.display());
        write_executable(&hc, &script).expect("fake hc");
        let path = TempDatabase::new("claim").expect("database");
        let (archons, store) = archons_at(&path, &hc);
        let claims = archons.claims.clone();
        let claiming = claims.hold().expect("claim");

        // Execute
        let closing = thread::spawn(move || archons.close_terminal("herald"));
        thread::sleep(Duration::from_millis(100));
        store.set_agent_state("herald", ArchonState::Working, None, 200).expect("claim the wake");
        drop(claiming);

        // Assert
        let left = closing.join().expect("thread").expect("close");
        assert_eq!((left, closed.exists()), (ArchonActivity::Occupied, false));
    }
}
