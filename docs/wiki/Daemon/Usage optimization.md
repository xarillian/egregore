---
summary: Circuit breakers, schedule windows, role pools, dispatch gating, stall windows, the shared build cache, and the CPU and memory limits of agents.
tags: [egregore/daemon]
---
# Usage optimization

- **Quota and rate-limit circuit breakers:** Track active slots, rate-limit errors, and cooldown deadlines per harness and model in `swarm` daemon RAM (`InMemorySwarmState`), served to `egregore status` over `swarm.sock`. When one harness hits a cap, dispatch shifts eligible work to remaining harnesses instead of retrying the blocked harness. When every harness with slots is cooling down, the daemon stops polling until one can start an agent. See [[Daemon pass#When no agent can start]]. The operator can end a harness's cooldown early (see [[run#Ending a cooldown]]).
- **Allowance readings:** The daemon also keeps how much of each harness's allowance is used, and the output tokens that each role wrote in the last 7 days. The [[Desktop window#Sidebar|sidebar]] shows both, with the end of each cooldown. No dispatch decision reads them. See [[Harnesses#Where usage limits come from]].
- **Schedule windows:** Each harness in `~/.config/egregore/config.toml` has `daytime_slots` and `nighttime_slots`. `[schedule]` sets daytime from `daytime_start_hour` (default `8`) to `daytime_end_hour` (default `22`) in `America/Regina`, so the daemon can keep headroom during interactive work and drain queued work overnight. `max_concurrent` on a project caps its parallel runs. [[Harness slots]] says which agents hold the slots.
- **Role pools:** `[[role_slots]]` in the machine config gives each role (`spec`, `implementation`, `aeon`) its own slot pool. Each entry sets `role`, `harness` (which needs a `[harnesses.<name>]` table), an optional `model` and `effort` that fall back to the harness's `default_model` and `default_effort`, `daytime_slots` and `nighttime_slots`, and an optional `context_limit` (see [[Harnesses#Context limit]]). A role's entries, in config order, are its pool. The daemon takes the first entry that can run the work now: its harness and its `(harness, model)` are not cooling down, the entry has a free slot, and the harness is under its own limit, which stays a ceiling over every role. A rate-limited launch cools its whole harness, so the work falls through to the next entry on another harness. An aeon refusal cools only its `(harness, model)`, which also skips `spec` and `implementation` entries on that model. When no entry qualifies, the work waits for a later pass and the log names each skipped entry and why. Pools do not route by issue type or label, so every entry in a pool must handle any task of its role. A role with no entries draws from the harness pools: one entry per `[harnesses.<name>]` table in config order, with that harness's defaults and counts. The aeon is the exception: without entries, it runs its default chain. See [[Aeon configuration]]. `egregore diagnose` and config loading fail on an unknown role, an unlisted harness, a role with zero slots in both windows, two entries in one role with the same harness and model, and a leftover `[[routing]]` table, which role pools replaced. `egregore config migrate` comments the table out. See [[config]].

  ```toml
  [[role_slots]]
  role = "spec"
  harness = "claude"
  model = "fable"
  daytime_slots = 1
  nighttime_slots = 1

  [[role_slots]]
  role = "implementation"
  harness = "pi"            # model and effort come from the pi harness defaults
  daytime_slots = 1
  nighttime_slots = 2
  ```
- **Dispatch gating:** On GitHub, the daemon triages a Todo issue at pickup and dispatches it only when it passes, so under-specified issues never launch an agent. The red-branch pause stops dispatch to a repository while its default branch CI is failing. The daemon triages only an issue that the dispatch forecast would launch now, so an issue that waits for a slot costs no classifier call, and a failed triage moves the issue to Backlog so no later pass repeats it. GitLab and Linear keep their ready stages, and the daemon dispatches their ready issues as before.
- **Stall windows:** Each harness has `stall_minutes` (default `30`, never `0`), the time its agents may go without the step their stage expects before the [[Stall watch|stall watch]] nudges them, and again after the nudge before it stops them. A stopped agent frees its slot and no longer holds the sleep inhibitor. `max_session_stalls` limits how often one session is resumed after a stop.
- **Shared build cache:** When `[worktree].shared_target_dir` is enabled, agents copy compiled dependencies between worktrees. See [[Usage optimization#Shared build cache]].

## Shared build cache

Each worktree builds in its own `target/` directories. The worktrees of a project share the dependencies they compiled through `.agents/target` in the main checkout. The daemon creates that directory at launch and names it in `EGREGORE_SHARED_TARGET` in the agent's own environment. If the daemon cannot create the directory, it logs the error and starts the agent without sharing.

- **At `start`**, the hook copies the units that the worktree lacks into its `target/`. A unit is one crate that Cargo compiled, or one run of a build script.
- **At `stop`**, the hook copies newly compiled units to the store, after the checks.

Two agents that start with an empty store both compile everything. The first one to stop fills the store for later agents.

### What is shared

A unit is shared when its package depends on no path package, directly or through others. The hooks read the packages from each `Cargo.lock` that git tracks, so `ui/` shares its dependencies as the main workspace does. A worktree keeps these units to itself:

- The workspace's own crates, with their build scripts, macros, tests, and programs
- Path dependencies outside the workspace, such as the crates that `ui/` uses from `crates/`
- Registry and git packages that depend on a crate patched to a path, such as the `llrt` crates, which depend on the patched `rquickjs`
- Runs of a build script that printed the path of another unit in the worktree, or wrote the worktree's path into a text file that is not a Rust source. That path would break when the worktree is removed.

A crate that keeps its own `OUT_DIR` as a string, instead of including a file from it, is still shared. The string names the worktree that compiled it. No dependency of this project did so in December 2026.

Cargo gives a workspace's own crate the same file name in every worktree. Worktrees that build in one directory, with `CARGO_TARGET_DIR` or `build.build-dir`, therefore run each other's programs. A different `RUSTC_WORKSPACE_WRAPPER` for each worktree does not prevent that, because Cargo ignores it for a patched crate and `cargo clippy` replaces it.

### Limits of the store

- **A unit is there whole or not at all.** The hook renames a finished copy into the store, and moves a unit's fingerprint into `target/` last. Cargo ignores a unit without a fingerprint.
- **The hook skips a `target/` that Cargo is building in.** The next `start` or `stop` copies its units.
- **Copies at `start` stop after 20 seconds.** Harnesses stop the hook after 30. The next `start` copies the rest. On Btrfs the whole store takes less than a second, because the copies share their blocks. On a file system that cannot share blocks, such as ext4, every byte is copied, and a worktree gets only what fits in that time.
- **Every file that one `start` copies gets the same modification time.** Cargo compiles a crate again when a dependency is newer, and the store mixes units from several worktrees. The hook leaves out a run of a build script when a file that the script asked Cargo to watch has changed since.
- **A store lasts 14 days.** The next `start` takes an older one out of use, and the next `stop` deletes it. Every toolchain and every change to `Cargo.lock` adds units, and nothing says which ones a build still needs. A copied unit never goes back to the store, so a new store holds only units that a build compiled. Deleting `.agents/target` by hand is safe too.
- **A failed copy never stops an agent.** The hook writes the error to stderr, and Cargo compiles what is missing.
- **The layout of `target/` is private to Cargo.** Only `crates/harness/env/src/shared_units.rs` relies on it. The tests beside it build packages with the pinned toolchain, so an update that changes the layout fails there.

### Disk use and duration

The first `cargo test --workspace --no-run --locked -j 4` of a worktree, measured on 2026-12-29 on Btrfs with Rust 1.99.1 and `CARGO_INCREMENTAL=0`. Disk use counts only the blocks that no other directory shares. Each build ran once, on a machine with 16 cores where other agents also worked.

| Workspace | Nothing shared | Dependencies shared |
|---|---|---|
| Main workspace | 57 s, 209 crates, 1.8 GiB | 32 s, 34 crates, 1.0 GiB |
| `ui/` | 10 min 1 s, 697 crates, 13.1 GiB | 3 min 10 s, 31 crates, 7.3 GiB |

On Btrfs a copy shares its blocks with the original, so the store of 5.8 GiB held no blocks of its own. On a file system without shared blocks, such as ext4, the store and each worktree hold full copies. Sharing then saves time and costs disk. That case is not measured. A full copy of 5.4 GiB on the same machine took 72 s.

With an unoptimized `egregore`, the first `stop` took 0.35 s and the first `start` 0.20 s. A `stop` with nothing new took 8 to 15 ms, compared with 5 ms without sharing.

## CPU and memory limits

On Linux, the daemon starts every servitor, archon, and aeon in a systemd scope of its own inside `egregore-agents.slice` of the user manager. The slice holds the limits that all agents and everything they start share, with no fixed part for each agent.

| Key | Meaning | Default | Range |
|---|---|---|---|
| `cpu_share` | Part of all cores, as `CPUQuota` | 0.75 | 0.05 to 1 |
| `memory_share` | Part of the physical memory, as `MemoryMax` | 0.5 | 0.1 to 1 |

Both keys are at the top level of the [[Machine config]]. An `[archons.<name>]` table takes the same two keys, which limit the scope of that archon. An archon's share is also a part of the whole machine, so a value above the slice's has no effect.

- **At `MemoryMax`**, the kernel stops the process in the slice with the highest score, and the other agents keep working. It can stop more processes within a few milliseconds, before the memory of the first is free. The slice and its scopes get no swap (`MemorySwapMax=0`), and `OOMPolicy=continue` keeps the rest of the scope running.
- **Below `MemoryMax`**, nothing slows the agents down, because the daemon sets `MemoryHigh=100%`. Above `MemoryHigh`, the kernel throttles processes and stops none. Agents whose memory it could not reclaim would stay throttled and free nothing.
- **`MemoryMax` and `MemoryHigh` are always percentages**, and a lifted one is `100%`. `systemctl set-property` keeps a percentage and an absolute value of one limit in two files, and at the next `daemon-reload` the percentage wins. An `infinity` would therefore bring back the percentage that an earlier daemon set.
- **Which process stops:** an agent and `bwrap` run at an `oom_score_adj` of 200. The daemon sets `BASH_ENV` to a file below `$XDG_STATE_HOME/egregore/environments` that raises each command an agent's Bash runs to 500, so the kernel stops a build before its agent. The file also reads the file that `BASH_ENV` named for the daemon. Only Bash reads `BASH_ENV`. A command that a harness runs in another shell, such as zsh, keeps the agent's score, so the kernel may stop the agent instead.
- **A changed share** applies to running agents on the next config reload, without a restart. A daemon that starts puts its limits on the slice and on the archons that already run.
- **Where `/tmp` is held in memory**, such as a servitor's sandbox, its files count against the limit.

An archon attached with `egregore archon attach` starts in the slice under the same limits.

### At the shared memory limit

While agents are at the shared memory limit, the daemon starts no servitor, archon, or aeon, and holds each message that needs a [[Harness slots|slot]]. A working agent still gets its messages, and so does a running aeon.

Every 5 seconds, the running daemon reads the memory of the slice. A reading is at the limit when either of these is true:

- **Memory that the kernel cannot reclaim** is at least 90% of `MemoryMax`. The daemon takes `memory.current` and subtracts `active_file`, `inactive_file`, and `slab_reclaimable` from `memory.stat`. Builds fill the slice with page cache, which the kernel drops when it needs the memory, so `memory.current` alone says too little.
- **The `oom` count** in the `memory.events.local` of the slice rose since the last reading. A stopped process frees its memory at once, so a reading after the stop can be low. The file leaves out an archon that reached a lower limit of its own.

The hold ends once 60 seconds pass without a reading at the limit. Held work starts at the next pass. A failed reading changes nothing and is logged as a fault.

The daemon log has one line when the limit is reached and one when it ends (see [[Daemon log and console]]), and [[status|`egregore status`]] shows how long the limit has lasted. Resting agents that keep their memory can hold the slice above 90% with no process left to stop. In that case, close an agent to free memory.

`egregore daemon run --once` reads the slice once, before it starts an agent.

### Memory pressure on one agent

The shared memory limit holds back new agents. It says nothing about whether a running agent can act: agents can work while the slice is at the limit, and resting agents can keep it there without end. The [[Stall watch#Time under memory pressure|stall watch]] therefore uses another reading, the `full` line of `memory.pressure` in the scope of each servitor. That line counts the time in which every process of the scope that had work waited for memory.

### What an agent hears about its limits

- **At the start:** the context of every servitor, archon, and aeon has a section headed `# From Egregore's limits`. The section states the CPU cores and the GiB of memory that all agents share. For an archon, the section also lists its own `cpu_share` and `memory_share`, its `agent_wakes_per_day` limit, and the `context_limit` of the model that runs it. On claude and pi, it adds that the handoff comes at 80% of the model's context window when that is lower (see [[Harnesses#Context limit]]). An archon on a machine without limits gets only that list.
- **Build jobs:** Egregore sets `CARGO_BUILD_JOBS` to the whole cores within the CPU limit, and at least 1. The limit is `cpu_share` of the slice, or the lower `cpu_share` of an archon. The variable overrides `build.jobs` in a cargo config file, even when the configured value is lower. A `--jobs` flag overrides the variable. The variable limits one cargo process, not all the builds on the machine together.
- **After a stopped process:** every 5 seconds, the running daemon reads `oom_kill` in the `memory.events` of each agent scope. When the count rises, the daemon tells the agent how many of its processes the system stopped, that memory ran out, and that the code may be correct. The kernel counts a process whether the scope, the slice, or the machine ran out of memory.

When the daemon tells an agent depends on the agent:

| Agent | When it hears |
|---|---|
| Servitor | While it is working. An idle servitor hears once it works again. |
| Aeon | At once, idle or working. |
| Archon | At its next wake, from a waking item in its mailbox. The wake is an event and does not count against `agent_wakes_per_day`. |

A paused or stopped daemon sends nothing, and agents hear after a resume. The daemon cannot see a stop in a scope that ends before the next reading. `egregore daemon run --once` reads no scopes.

A changed share applies to running scopes at once. The context and `CARGO_BUILD_JOBS` change at the next launch, or at the next turn of a warm archon worker.

The limits need a systemd user session and systemd 254 or later. The daemon checks at startup by starting a trial scope. Without one, agents start without limits, the daemon logs one warning that says why, and `egregore diagnose` fails its `agent-limits` check with the same reason. Run from inside the slice, where a sandbox hides the session bus, `diagnose` skips the check instead. macOS has no limit, and `diagnose` warns that agents have none. An agent that started before the daemon had limits stays outside the slice until it restarts.

### Measurements

These measurements predate `MemoryHigh=100%`. The daemon then set `MemoryHigh` to 90% of `MemoryMax`, so the durations include the throttling that agents no longer get. Nothing was measured again under the current limits.

The machine had 16 cores, 31.1 GiB of memory, and systemd 262. `cpu_share = 0.75` and `memory_share = 0.5` gave `MemoryHigh` 14.0 GiB and `MemoryMax` 15.5 GiB.

Eight cold `cargo build --locked --workspace --all-targets` runs started at once, each in a scope of its own in one slice with those limits. They stand in for eight agents and leave out the memory of the agents themselves. `RUSTC_WRAPPER` was unset and `CARGO_INCREMENTAL` was `0`.

| Target directory | Builds passed | Duration | `MemoryPeak` | `high` | `max` | `oom_kill` |
|---|---|---|---|---|---|---|
| Shared by all eight | 8 of 8 | 28 s | 3.3 GiB | 0 | 0 | 0 |
| One for each build | 8 of 8 | 342 s | 14.0 GiB | 48140 | 0 | 0 |

Agents do not build in one directory. See [[Usage optimization#Shared build cache]]. With a shared target directory, cargo's lock on the build directory lets one build compile at a time, so the peak is that of one build. With a directory for each, the builds reached `MemoryHigh`, where the kernel slowed them down and stopped no process. Other agents and the real-limit tests ran at the same time, outside the slice, so the durations are not those of an idle machine. The lowest `MemAvailable` sampled was 3.0 GiB.

A runaway `tail /dev/zero` in a slice with `MemoryMax=128M` and `MemoryHigh=115M` was stopped after 27 seconds. The load of the machine changes that time: with the eight builds running, a test run that stopped the same runaway took 346 seconds instead of 20. The time for a slice of the default size is not measured.

## Agent wake limit

`agent_wakes_per_day` in `[archons.<name>]` limits how many times in one calendar day (in the system time zone) other agents can wake an archon. The default is `20`, and `0` means no limit.

- **What counts:** A `mailbox` wake whose waking items all come from a servitor, the aeon, or another archon, or a manual wake that another archon requests with `egregore archon wake` over its own socket. A wake that also carries an operator message or an event does not count. A retry or a reoffer does not count.
- **At the limit:** Messages from other agents and manual wakes from other archons wait until the next midnight in the system time zone. The operator, events, the schedule, alarms, retries, and reoffers still wake the archon and carry no fresh message held at the limit.
- **What the archon sees:** The session start section states `agent_wakes_per_day`, and every wake envelope includes a `limits:` line showing wakes by other agents used (before the current wake) and allowed, alongside `context_tokens`.

The former `[archons.<name>.budget]` table (`max_wakes_per_day`, `max_writes_per_hour`, `max_turn_secs`, and `max_budget_usd`) is removed. `egregore config migrate` moves `max_wakes_per_day` to `agent_wakes_per_day` and deletes the other three keys.

## See also

- [[Machine config]]
- [[Servitor sandbox]]
- [[Harness slots]]
- [[Daemon pass]]
- [[Stall watch]]
- [[Project manifest]]
