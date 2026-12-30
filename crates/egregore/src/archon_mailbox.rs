//! Puts work on an archon's pull request into its mailbox, and stops its warm process when a new sandbox is needed.

use std::collections::BTreeSet;

use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{ArchonActivity, ArchonMailbox, Letter, PullRequestMail, RepoId};
use egregore_swarm_core::{ItemClosure, MailboxPriority, MailboxStatus, PULL_REQUEST_SOURCE, PeerRole};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};

use crate::persistent_runner::{PersistentPoolHandle, item_of_letter};

/// The archons of this machine, as a daemon pass reaches them.
pub(crate) struct MachineArchons {
    store: SwarmStore,
    pool: PersistentPoolHandle,
}

impl MachineArchons {
    pub(crate) const fn new(store: SwarmStore, pool: PersistentPoolHandle) -> Self {
        Self { store, pool }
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
        // A turn is claimed in the store before its worker leaves the pool.
        let claimed = self.store.get_agent(archon)?.is_some_and(|agent| agent.state.is_busy());
        Ok(if claimed || self.pool.is_occupied(archon) { ArchonActivity::Occupied } else { ArchonActivity::Resting })
    }

    fn hibernate(&self, archon: &str, now_epoch_secs: u64) -> Result<ArchonActivity> {
        if self.activity(archon)? == ArchonActivity::Occupied {
            return Ok(ArchonActivity::Occupied);
        }
        self.pool.hibernate(&self.store, archon, now_epoch_secs)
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
    use std::path::{Path, PathBuf};

    use egregore_factory_rules::ports::{ArchonActivity, ArchonMailbox as _, Letter, PullRequestMail, RepoId};
    use egregore_swarm_core::{
        AgentLifecycle, ArchonState, MailboxPriority, PULL_REQUEST_SOURCE, PeerRole, TriggerKind, WakeSource,
    };
    use egregore_swarm_store::{NewMailboxItem, NewWakeBatch, SwarmStore};

    use super::{MachineArchons, close_pull_request_items};
    use crate::persistent_runner::PersistentPoolHandle;

    fn database(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("egregore-archons-{label}-{}.db", std::process::id()));
        drop(std::fs::remove_file(&path));
        path
    }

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

    /// Returns the archons over the database at `path`, and a second connection to it that knows herald.
    fn archons_at(path: &Path) -> (MachineArchons, SwarmStore) {
        let store = SwarmStore::open(path).expect("store");
        drop(store.ensure_agent("herald", AgentLifecycle::OnDemand, 100).expect("herald"));
        let pool = PersistentPoolHandle::new().expect("pool");
        (MachineArchons::new(SwarmStore::open(path).expect("store"), pool), store)
    }

    #[test]
    fn mail_waits_from_the_daemon_until_a_completed_turn_closes_it_and_the_same_event_never_queues_again() {
        // Setup
        let path = database("mail");
        let (archons, store) = archons_at(&path);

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
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn a_letter_wakes_the_archon_once_and_is_no_unfinished_work_on_a_pull_request() {
        // Setup
        let path = database("letter");
        let (archons, store) = archons_at(&path);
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
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn an_item_that_names_no_pull_request_does_not_hide_the_others() {
        // Setup
        let path = database("unreadable");
        let (archons, store) = archons_at(&path);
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
        drop(std::fs::remove_file(&path));
    }

    #[test]
    fn only_an_archon_out_of_a_turn_is_hibernated() {
        // Setup
        let path = database("hibernate");
        let (archons, store) = archons_at(&path);
        store.set_agent_state("herald", ArchonState::Working, None, 200).expect("working");

        // Execute
        let working = archons.hibernate("herald", 210).expect("hibernate");
        let state_after_refusal = store.get_agent("herald").expect("get").expect("herald").state;
        store.set_agent_state("herald", ArchonState::WarmIdle, None, 220).expect("idle");
        let idle = archons.hibernate("herald", 230).expect("hibernate");

        // Assert
        assert_eq!((working, state_after_refusal), (ArchonActivity::Occupied, ArchonState::Working));
        assert_eq!(idle, ArchonActivity::Resting);
        assert_eq!(store.get_agent("herald").expect("get").expect("herald").state, ArchonState::Sleeping);
        drop(std::fs::remove_file(&path));
    }
}
