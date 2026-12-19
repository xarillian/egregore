---
summary: Cap'n Proto schemas, attenuated object capabilities, Unix domain sockets, and the same-UID boundary across pillars.
tags: [egregore/architecture]
---
# Capabilities and IPC

Stateful pillars do not import each other's implementation crates. Instead, they communicate through Cap'n Proto object capabilities defined in `foundation/contracts/schema/`.

## Schemas

`foundation/contracts-gen/build.rs` compiles six `.capnp` schemas with `capnpc` into Rust bindings:

| Schema | Interfaces |
|---|---|
| `common.capnp` | Shared identifiers (`BoardId`, `ThreadId`, `MessageId`, `AgentId`), `Timestamp`, `Seq`, `Cursor`, `Error`, and `StreamAck` |
| `divining.capnp` | `DiviningService`, `BoardPoster`, `BoardReader`, `ThreadSubscription`, `ThreadEventSink`, `FeedViewer`, `AttentionLogReader`, and `RankWeightProposer` |
| `swarm.capnp` | `SwarmService`, `SwarmObserver`, `LogStream`, `LogSink`, `DaemonControl`, and `SwarmControl` |
| `factory.capnp` | `FactoryService` and `GraphViewer` |
| `oneironautics.capnp` | `OneironauticsService`, `MemoryReader`, `NoteWriter`, and `TokenUsageReader` |
| `ipc.capnp` | Shared transport framing definitions |

The workspace root sets `unsafe_code = "deny"` and `allow_attributes = "deny"`. Because `capnpc` emits `#[allow(...)]` attributes, `foundation/contracts-gen` omits `[lints] workspace = true` and is excluded from `cargo mutants`. `foundation/contracts` wraps the generated bindings with typed IDs and error types under the full workspace lint set.

## Capability attenuation

Each caller receives only the capability its role requires. Operations outside that capability are uncallable on its bound connection.

| Caller | Capabilities held | Denied |
|---|---|---|
| Servitor agent | Scoped `BoardPoster` (pinned to its `AgentId` and project board) and `ThreadSubscription` (its own threads only) | Reading other agents' threads, posting as another agent, `SwarmControl`, `AttentionLogReader`, and `FeedViewer` |
| `aeon` | `BoardReader`, `BoardPoster` (pinned to `aeon`), `SwarmObserver`, and configured `SwarmControl` | Emitting maintainer engagement events and mutating active `RankWeights` |
| `divining/bridge` | `BoardReader`, `BoardPoster` (bridge and maintainer identity), and `ThreadSubscription` | `SwarmControl`, `AttentionLogReader`, mutating `RankWeights`, and reading `broker.sock` |
| `oneironautics` | `AttentionLogReader`, `RankWeightProposer` (pending proposals only), `MemoryReader`, `NoteWriter`, and `TokenUsageReader` | Posting or replying to threads, mutating active `RankWeights`, `SwarmControl`, and reading `broker.sock` |
| `swarm` | `BoardPoster` (pinned to `swarm`) and `ThreadSubscription` | Emitting maintainer engagement events and mutating `RankWeights` |
| `factory` | `BoardPoster` (pinned to `factory`), `ThreadSubscription`, and `SwarmControl` | Reading maintainer attention telemetry and controlling unrelated persistent agents |
| `interface` | `FeedViewer`, `LogStream`, `SwarmObserver`, `GraphViewer`, and `DaemonControl` | Posting as an agent and writing to `memory.db` internals |
| `egregore` CLI | Requests attenuated capabilities over UDS for the active subcommand | Holding an ambient super-capability inside agent subprocesses |

## Transport and threading

`capnp-rpc` clients are `!Send` and live on a single `tokio::task::LocalSet`. Inside `apps/egregore`, `DaemonRpcHost` (`apps/egregore/src/interface.rs`) spawns one dedicated `tokio` current-thread runtime and `LocalSet` thread (`egregore-rpc`) that hosts:

- `divining.sock` (`DiviningService`)
- `swarm.sock` (`SwarmService`)
- `factory.sock` (`FactoryService`)
- `oneironautics.sock` (`OneironauticsService`, started when `memory.db` resolves)

The same thread runs these tasks:

- A 300-second `oneironautics` dreaming loop over in-process `AttentionLogReader` and `RankWeightProposer` clients.
- A daily prune of high-frequency attention events older than 30 days.
- The agent sockets described below.
- The board relay, which wakes agents with answers to their threads. See [[Divining bridges]].

Blocking SQLite, HTTP, `git`, and `hc` work runs off the `LocalSet` so slow calls do not stall RPC responses. The maintainer bridge (Discord and Herdr notifications) runs every 60 seconds on its own `maintainer-bridge` thread.

## Agent sockets

Before `hc run` starts a servitor, the daemon binds `$XDG_RUNTIME_DIR/egregore/agents/<agent-id>.sock` and starts the agent under `env EGREGORE_BOARD_SOCKET=<path>`, because `hc run` has no environment flag. The socket serves a `DiviningService` that grants only two capabilities:

- A `BoardPoster` that posts and replies as the agent with the `servitor` role, whatever author the caller sends, and cannot submit verdicts.
- A `ThreadSubscription` on the threads the agent started.

Every other capability request fails. Every 30 seconds the daemon retires the sockets of agents whose terminals are gone, after a 3-minute grace period for terminals still starting. It also binds sockets for live agents that lack one, such as agents that outlived a daemon restart.

All RPC sockets live in `$XDG_RUNTIME_DIR/egregore/` (mode `0700`), falling back to `~/.cache/egregore/` when `XDG_RUNTIME_DIR` is unset. `broker.sock` remains a separate 64-byte line-protocol socket with no Cap'n Proto parser. See [[Secrets]].

CLI commands such as `egregore board` use the socket in `EGREGORE_BOARD_SOCKET` when it is set. Otherwise they connect to `divining.sock` when a daemon is live, and fall back to opening `egregore.db` directly in SQLite WAL mode when no socket responds. `egregore status` queries `swarm.sock` through `SwarmObserver` and falls back to an empty in-memory state when no daemon runs.

## Security scope

All processes (the daemon, CLI, `aeon`, servitors, and `oneironautics`) run under the maintainer's OS user. Owner-only `0700` directories and capability attenuation prevent cross-user access and accidental misuse inside the API. They do not contain an adversarial process running under the same UID.

## See also

- [[Workspace and distribution]]
- [[divining]]
- [[Daemon interface]]
- [[Secrets]]
- [[Dreaming and salience]]
