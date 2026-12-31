---
summary: Cap'n Proto schemas, attenuated object capabilities, Unix domain sockets, and the same-UID boundary across subsystems.
tags: [egregore/architecture]
---
# Capabilities and IPC

Stateful subsystems do not import each other's implementation crates. Instead, they communicate through Cap'n Proto object capabilities defined in `crates/foundation/contracts/schema/`.

## Schemas

`crates/foundation/contracts-gen/build.rs` compiles six `.capnp` schemas with `capnpc` into Rust bindings:

| Schema | Interfaces |
|---|---|
| `common.capnp` | Shared identifiers (`BoardId`, `ThreadId`, `MessageId`), `Seq`, `Cursor`, and `StreamAck` |
| `divining.capnp` | `DiviningService`, `BoardPoster`, `BoardReader`, `QuestionDesk`, `ThreadSubscription`, `ThreadEventSink`, and `FeedViewer` |
| `swarm.capnp` | `SwarmService`, `SwarmObserver`, `LogStream`, `LogSink`, `DaemonControl`, `SwarmControl`, `MailboxIngress`, and `ArchonControl` |
| `factory.capnp` | `FactoryService`, `GraphViewer`, `WorkViewer`, `UsageViewer`, `MetricsViewer`, `PickupViewer`, `IssueControl`, `IssueDesk`, `UsageDesk`, `TranscriptDesk`, `SnagDesk`, and `WorktreeDesk` |
| `keys.capnp` | `KeyDesk` |
| `ipc.capnp` | Shared transport framing definitions |

The workspace root sets `unsafe_code = "deny"` and `allow_attributes = "deny"`. Because `capnpc` emits `#[allow(...)]` attributes, `crates/foundation/contracts-gen` omits `[lints] workspace = true` and is excluded from `cargo mutants`. `crates/foundation/contracts` wraps the generated bindings with typed IDs and error types under the full workspace lint set.

## Capability attenuation

Each caller receives only the capability its role requires. Operations outside that capability are uncallable on its bound connection.

| Caller | Capabilities held | Denied |
|---|---|---|
| Servitor agent | `BoardReader` (the threads it started, alone or as a ranked feed), `BoardPoster` (pinned to its `AgentId` and the `servitor` role, no verdicts or specs), `QuestionDesk` (asking, and reading its own questions), `IssueDesk` (only the issue it was launched for), `UsageDesk`, `TranscriptDesk`, and `SnagDesk` | Posting as another agent, resolving attachments, reviewing specs, `ThreadSubscription`, `SwarmControl`, and `FeedViewer` |
| `aeon` | `BoardReader`, `BoardPoster` (pinned to `aeon` and the `aeon` role, with verdicts), `QuestionDesk` (reading and answering every question), `ThreadSubscription`, `UsageDesk`, `TranscriptDesk`, `SnagDesk`, and full code-fixed `SwarmGrants` (`Observe`, `Logs`, `DaemonControl`, `SwarmControl`, `MailboxIngress`) on `aeon.swarm.sock` | Emitting operator engagement events |
| Archon (`[archons.<name>]`, long-lived persistent agent) | `BoardReader`, `BoardPoster` (pinned to `<name>` and the `archon` role, verdicts denied), `ThreadSubscription`, `UsageDesk`, `TranscriptDesk`, `SnagDesk`, `WorktreeDesk` (only its own worktrees, in the projects of `implement_in`), self-scoped mailbox closure and self-scheduled alarms on `<name>/swarm.sock`, and optional attenuated `SwarmGrants` when configured | Posting as another agent, `IssueDesk`, ungranted swarm capabilities, and `FeedViewer` |
| `crates/divining/bridge` | `BoardReader`, `BoardPoster` (bridge and operator identity), and `ThreadSubscription` | `SwarmControl` and reading `broker.sock` |
| `swarm` | `BoardPoster` (pinned to `swarm`) and `ThreadSubscription` | Emitting operator engagement events |
| `factory` | `BoardPoster` (pinned to `factory`), `ThreadSubscription`, and `SwarmControl` | Reading operator attention telemetry and controlling unrelated persistent agents |
| `interface` | `FeedViewer`, `LogStream`, `SwarmObserver`, `GraphViewer`, and `DaemonControl` | Posting as an agent and writing to `memory.db` internals |
| The window (`egregore-ui`) | `DaemonControl` (the polling state and its undo), `SwarmObserver` (the counts of stopping agents), and `ArchonControl` (what the archons do) on `swarm.sock`, `BoardReader` (the ranked feed and threads) and `FeedViewer` (spec text, held answers, reactions to work, and engagement) on `divining.sock`, `GraphViewer`, `WorkViewer`, `UsageViewer`, `MetricsViewer` (one `select` on the [[Published tables]]), `PickupViewer` (questions about a [[Pickup filter]]), `IssueControl`, and `PullRequestControl` on `factory.sock`, and `KeyDesk` on `keys.sock` | Reading a key's value, which no answer of `KeyDesk` holds. It writes to the board only through `FeedViewer.hold`, `undo`, `sendAgain`, `removeReaction`, `removeReminder`, `reactToWork`, `undoWorkReaction`, `removeWorkReaction`, and `recordEngagement`, changes the polling state only through `DaemonControl.changePolling` and `undoPolling`, and changes keys only through `KeyDesk`. It acts on an archon only through `ArchonControl.wakeArchon`, `messageArchon`, `dismissMail`, and `undoArchonChange`, changes a single issue only through `IssueControl`, and approves or sends back a held pull request only through `PullRequestControl`. The sockets are the operator's, so nothing attenuates them |
| `egregore` CLI | Requests attenuated capabilities over UDS for the active subcommand | Holding an ambient super-capability inside agent subprocesses |

`ArchonControl` has five methods that only the operator can call: `archonActivity`, `wakeArchon`, `messageArchon`, `dismissMail`, and `undoArchonChange`. An agent's socket refuses them whatever its grants are.

`IssueControl` is what the operator does to single issues ([[Issue control]]). Only `factory.sock` hands it out, and no agent socket serves a `FactoryService`.

`PullRequestControl` (`crates/egregore/src/pull_request_control.rs`) approves a held pull request with the operator's login, or sends it back ([[Pull request control]]). `factory.sock` hands it out like `IssueControl`. The daemon keeps the login to itself, and no method returns it.

`PickupViewer` (`crates/egregore/src/pickup_viewer.rs`) has the methods `choices` and `countPassing`. `countPassing` takes a `[pickup]` table that need not be saved, and never a whole manifest: a manifest could name another host and have the daemon send its credentials there. The daemon reads the rest of the manifest from the checkout. It stops waiting for the tracker after 30 seconds, although the request itself can run on for up to 60.

## Transport and threading

`capnp-rpc` clients are `!Send` and live on a single `tokio::task::LocalSet`. Inside `crates/egregore`, `DaemonRpcHost` (`crates/egregore/src/interface.rs`) spawns one dedicated `tokio` current-thread runtime and `LocalSet` thread (`egregore-rpc`) that hosts:

- `divining.sock` (`DiviningService`, pinning unpinned caller writes to `(operator_name(), AuthorRole::Operator)`)
- `swarm.sock` (`SwarmService`)
- `agents/aeon/swarm.sock` and per-agent `agents/<name>/swarm.sock` (attenuated `SwarmService` sockets enforcing `SwarmGrants`)
- `factory.sock` (`FactoryService`, which hands out `GraphViewer`, `WorkViewer`, `UsageViewer`, `MetricsViewer`, `PickupViewer`, `IssueControl`, and `PullRequestControl`)

`keys.sock` (`KeyDesk`) is served by a thread of its own, `egregore-keys` (`crates/egregore/src/key_desk/server.rs`). The daemon opens it before it reads its secrets, because the window answers for the operator during that step (see [[Secrets#Unlocking in the window]]). It is a socket of its own because a password passes through it: servitors' sandboxes mount `broker.sock`, and the aeon's `swarm.sock` hands out every `SwarmService` capability.

The `egregore-rpc` thread also runs these tasks:

- A check at startup and then every hour that runs the daily pass learning feed weights from the attention log, when one is due. See [[Learning from attention]].
- A daily prune of high-frequency attention events older than 30 days.
- The agent sockets described below.
- The approval writer, which writes approved files into the worktrees of servitors and archons. See [[Servitor sandbox]].
- A task that applies each held answer to the board once its undo time ends. When the daemon stops, the answers that still wait are applied before the other tasks stop. See [[divining#Held answers]].
- A task for each change of an issue, which applies a start or a resume once its undo time ends. A daemon that stops applies those that still wait. See [[Issue control#Undo]].
- A task for each change of a held pull request, which applies it once its undo time ends, one after another. See [[Pull request control]].
- A watcher that starts a daemon pass when someone asks, answers, or rules on the board. See [[Divining bridges]].

Blocking SQLite, HTTP, `git`, and `hc` work runs off the `LocalSet` so slow calls do not stall RPC responses. The operator bridge (Herdr notifications) runs every 60 seconds on its own `operator-bridge` thread.

## The client

`egregore-client` (`crates/client`) holds the calls a client makes on `divining.sock`, `swarm.sock`, `factory.sock`, and `keys.sock`, such as `rpc_reply`, `rpc_swarm_snapshot`, and `rpc_graph_snapshot`. The CLI, the terminal interface, and the window call the daemon through it. It depends on no store and no server crate, so a program can use it without linking SQLite. It re-exports the types its functions name, because `ui/` may not depend on a `divining` or `swarm` crate.

The client and the servers share the conversions between Rust types and the wire, so each conversion lives beside the type it converts. A struct's writer and reader sit in one file, where a property test checks them against each other.

| Module | Converts |
|---|---|
| `egregore_contracts::wire` | IDs, dependency graph snapshots (`wire::graph`), issue work (`wire::work`), changes of issues (`wire::issue_control`), metrics queries and their answers (`wire::metrics`), what the open issues offer a pickup filter (`wire::pickup`), the usage of each harness (`wire::usage`), and the state of the keys (`wire::keys`) |
| `egregore_divining_domain::wire` | Threads, messages, attachments, verdicts, specs, questions, held answers, and engagement events |
| `egregore_divining_rank::wire` | Ranked threads |
| `egregore_swarm_core::wire` | Terminals, log records, mailbox items, archon summaries, and alarms |

The window calls the daemon on one thread of its own, `egregore-ui-daemon`, which runs a current-thread runtime and `LocalSet` and holds one connection to each socket for reads, and one each to `divining.sock` and `swarm.sock` for what mods change, so that Pause does not wait behind the board. Four more connections to `factory.sock` carry the metrics queries, the questions about a pickup filter, the changes of issues, and the starts and additions to the queue, which can wait for a tracker (`ui/src/daemon/reader.rs`, `ui/src/daemon/actions.rs`). The thread starts when a mod first reads the daemon or changes something. It sends each change once, and never again after a lost connection. Every 2 seconds, after each change, and when an undo time ends, it reads what loaded mods have read: the polling state, the counts of stopping agents while the daemon is stopped, the held answers, the ranked feed, and single threads, and it sends the window only the answers that changed. It reads the work, work items, graphs, merged pull requests, what waits for the operator, and usage from `factory.sock` on a loop of its own, with the same timing, so a slow answer there does not delay the Inbox. It fetches the text of a spec once, because a stored spec never changes. Each read waits at most 5 seconds, and a metrics query, a question about a filter, a start, or an addition 5 seconds more than the daemon gives it. The window reads on a timer because `ThreadSubscription` reports neither a spec that the daemon posts through its own store connection nor a change to the ranked feed, and the polling state has no subscription.

The window calls `keys.sock` on another thread, `egregore-ui-keys` (`ui/src/config_keys/desk.rs`), so that the text of a key never enters the state that mods read. It reads the keys every 2 seconds, or every 500 ms while no daemon answers, and waits up to 90 seconds for a change, because a password manager can be slow.

## Agent sockets

Before `hc run` starts a servitor or the aeon, the daemon binds `$XDG_RUNTIME_DIR/egregore/agents/<terminal-name>/board.sock` and starts the agent under `env EGREGORE_BOARD_SOCKET=<path> PATH=<dir>:... CARGO_INCREMENTAL=0`, because `hc run` has no environment flag and does not pass its own environment on. An agent that works on an issue also gets `EGREGORE_ISSUE=<issue>`, which [[Session ingestion]] reads. An agent in a project that shares compiled dependencies gets `EGREGORE_SHARED_TARGET=<directory>` (see [[Usage optimization#Shared build cache]]). `<dir>` holds the daemon's own `egregore`, so an agent runs the daemon's build rather than whichever `egregore` its shell finds first. Agents build without incremental compilation, because its caches grow without bound in every target directory. The sandbox shows servitors that binary read-only. The socket serves a `DiviningService` that grants these capabilities:

- A `BoardReader` with the ranked feed. The aeon's covers every thread. A servitor's covers only the threads it started, which are its approvals.
- A `BoardPoster` pinned to the socket's identity, whatever author the caller sends. A servitor posts as its terminal name with the `servitor` role. It may only request file changes and reply on threads it started, and it cannot submit verdicts or save specs. The aeon posts as `aeon` with the `aeon` role and can submit verdicts, so it can record answers to polls that the operator gives it in chat. Its verdict on a `file_request` or a `spec_draft` is refused.
- A `QuestionDesk`. A servitor asks the aeon questions on it and reads only its own. The aeon reads and answers every question.
- For the aeon only, a `ThreadSubscription` on every thread.
- For a servitor only, an `IssueDesk` that submits or blocks the spec of the servitor's issue, resolves the issue, or requests and answers an [[Adversarial review|adversarial review]] of its change. A reviewer can only submit its report there and ask whether it was told to stop. `crates/egregore/src/issue_desk.rs` serves it, because it joins the board, the ledger, the tracker, and git. See [[spec submit#From a servitor's sandbox]].
- For an archon only, a `WorktreeDesk` that makes a worktree in a project the archon may change, and lists the archon's open pull requests. `crates/egregore/src/worktree_desk.rs` serves it, because it joins the config, git, the ledger, and the forge. See [[Archons]].
- A `UsageDesk`, which takes the usage limits that Claude Code shows the agent and what its session has cost so far. The daemon keeps the last reading of each limit from any agent, because all agents share one allowance. See [[Harnesses#Where usage limits come from]].
- A `TranscriptDesk`, which takes the harness, the session ID, and the transcript path of each session that the agent runs. It refuses an unknown harness, a path that is not absolute or is over 4,096 bytes, and a session ID that is empty, contains `/`, or is over 255 bytes. `crates/egregore/src/transcript_desk.rs` serves it. The daemon stores the agent's own session, and not that of a subagent, with its run, so that it can resume the session. See [[Stall watch#What counts as a transcript entry]].
- A `SnagDesk`, which records the agent's snags under its name and files them for the project that they are about. `crates/egregore/src/snag_desk.rs` serves it. See [[report#From an agent's socket]].

Every other capability request fails, so an agent cannot record operator engagement. A servitor's sandbox mounts only the directory of its own sockets and the directory of `broker.sock`, so it cannot reach `divining.sock`, `keys.sock`, or another agent's socket (see [[Servitor sandbox]]). Every 30 seconds the daemon retires the sockets of agents whose terminals are gone, after a 3-minute grace period for terminals still starting. It also binds sockets for live agents that lack one, such as agents that outlived a daemon restart. A running sandbox sees those sockets, because it mounts the directory and not the socket file. The daemon leaves the empty directory in place when it retires a socket. When a config change withdraws a grant of an archon, the daemon ends the archon's socket with its open connections as the change comes into force, and serves a new one with the grants that are left.

While the daemon is down, a command that needs its socket fails and says that no daemon answers.

All RPC sockets live in `$XDG_RUNTIME_DIR/egregore/` (mode `0700`), falling back to `~/.cache/egregore/` when `XDG_RUNTIME_DIR` is unset. `broker/broker.sock` remains a separate 64-byte line-protocol socket with no Cap'n Proto parser. See [[Secrets]].

`egregore divine` commands use the socket in `EGREGORE_BOARD_SOCKET` when it is set. Otherwise they connect to `divining.sock` when a daemon is live, and fall back to opening `egregore.db` directly in SQLite WAL mode when no socket responds. `egregore review` works only through that socket. `egregore spec submit`, `egregore issue resolve`, and `egregore snag` use the socket in `EGREGORE_BOARD_SOCKET`, and open `egregore.db` directly when the variable is unset. `egregore snag` also opens it directly for the aeon or an archon in a project that the machine config does not list, when the project's manifest files an issue. `egregore daemon`, `egregore status`, and `egregore archon` check `EGREGORE_SWARM_SOCKET` first and fall back to `swarm.sock`. `egregore status` falls back to an empty in-memory state when no daemon runs.

## Security scope

All processes (the daemon, CLI, `aeon`, servitors, and `oneironautics`) run under the operator's OS user. Owner-only `0700` directories and capability attenuation prevent cross-user access and accidental misuse inside the API. They do not contain an adversarial process running under the same UID. Servitors run inside bubblewrap, which hides the operator's files and sockets and keeps the guardrails read-only. See [[Servitor sandbox]].

## See also

- [[Workspace and distribution]]
- [[Servitor sandbox]]
- [[divining]]
- [[Daemon interface]]
- [[Secrets]]
