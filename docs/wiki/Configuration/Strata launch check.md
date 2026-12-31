---
summary: The steps Egregore takes before it launches pi on a Strata-served model, and how it makes pi list that model.
tags: [egregore/configuration]
---
# Strata launch check

This note covers the check that runs before every pi launch on a model that a `[strata."<model>"]` table names. [[Local coding model]] holds the table's keys.

## Launch check

Before Egregore launches pi on a model with a `[strata."<model>"]` table, for a dispatched agent, a spec handover, a CI or conflict repair, or the [[Aeon]], it does these steps:

1. It takes the entry's lock file, `$XDG_STATE_HOME/egregore/strata/<model>.lock`. A second egregore process that launches on the same model waits here, so only the first one runs `serve`.
2. It reads `GET <base_url>/v1/models` and compares each listed id with the part of `model` after the provider.
   - The id is listed: the server is ready.
   - Another id is listed: Egregore refuses the launch and names both ids. It never stops a server that it did not start.
   - The server answers with an error or an empty list, as Strata does while it loads: Egregore waits for it without running `serve`.
   - Nothing listens: Egregore reads `MemAvailable`. Below `min_free_ram_gib` it refuses the launch and names both figures. Otherwise it runs `serve` once.
3. It waits until `/v1/models` lists the id, for at most `ready_timeout_secs` from the first read. A `serve` that exits non-zero or outlives the timeout is stopped, and the refusal quotes its last log lines.
4. It checks pi's catalog (see below).

A refusal is a launch error, not a rate limit. The daemon logs it and tries again on a later pass. It does not cool down `pi` or the model.

`serve` writes its output to `$XDG_STATE_HOME/egregore/strata/<model>.serve.log`, which each run replaces. Egregore writes the output to a file because `strata launch` leaves its engine running with the inherited output descriptors, and a pipe would stay open.

## Stopping servers

When `serve` starts a server, Egregore writes a marker file next to the entry's lock file under `$XDG_STATE_HOME/egregore/strata`. The marker records that Egregore started the server, and its modification time records when an agent last used it. Egregore never stops a server that it finds running without a marker. The marker does not identify the server process, though. Suppose a daemon dies without cleaning up, for example after a crash or SIGKILL, and the maintainer later starts a server by hand with the same model at the same `base_url`, as after a reboot. Egregore then takes that server for its own and can stop it. The next launch on the model starts the server again.

An agent uses a server when its terminal's `egregore.model` label names the entry's model. An [[Archons|archon]] uses it only during a turn, because its terminal stays open between them. Its next wake starts the server again, and so does opening a terminal for it when it has none. A message that the operator types into a resting archon does not start the server.

The wake of an archon waits while its server starts. The other archons go on.

 Every launch on the model and every check that finds such a terminal refreshes the marker.

The daemon runs the entry's `stop` command for a marked server that no agent uses at these times:

- At startup, and as a `--once` run exits, once the server has gone unused for `idle_stop_minutes`. A looping daemon may hold the server, or a launch may have readied it for a pi terminal that Herdr has not opened yet, so a recently used server keeps running.
- Every minute while a looping daemon runs, once the server has gone unused for `idle_stop_minutes`.
- At once, when a looping daemon exits on SIGINT, SIGTERM, or SIGHUP. Herdr sends SIGHUP and then SIGTERM when the daemon's terminal closes, so more SIGHUP and SIGTERM signals do not cut this round short. A second SIGINT, as from Ctrl-C pressed twice, ends the daemon at once with status 1.

When a machine config change removes an entry or moves it to another `base_url`, the daemon keeps tending the server it started for the old entry, with that entry's `stop` command, until the server or the daemon stops. The marker does not record the entry, so if the server outlives the daemon, as after a crash, stop it by hand. A launch that needs the old server's model or its `base_url` stops that server first. While an agent still uses it, or when its table sets no `stop`, the launch is refused and the daemon logs why, so two servers never hold the GPU for one model.

After `stop` succeeds, Egregore deletes the marker. When `hc kill` closes the daemon's terminal, Herdr sends SIGKILL about one second after SIGHUP, so a slow `stop` may not finish. The marker then stays, and the next daemon stops the server once it has gone unused for `idle_stop_minutes`.

Agent terminals outlive the daemon in Herdr, so outside a looping daemon's minute rounds the daemon leaves a server in use running and logs the terminals that use it. It also logs a server it leaves running because its table sets no `stop`, and a `stop` that fails. A log line that cannot be written does not keep the daemon from tending the next server, and a looping daemon tends again a minute after a round that failed. A marked server that no longer answers, or that serves another model, loses its marker without a `stop`. The `stop` command writes its output to `<model>.stop.log` beside the marker and gets 60 seconds to finish.

## Catalog refresh

pi must list the model before it starts on it. Otherwise pi resolves `--model` against its stored catalog, does not find the model, and starts on its default model. pi keeps the `llama.cpp` catalog in `~/.pi/agent/models-store.json`, which can keep an old entry. For example, it listed `qwen4-35b-a3b-balanced` at 131K after the server had moved to the GSQ-RCO build. `pi update --models` does not refresh that catalog in pi 1.8.0, because it refreshes catalogs without loading extensions, and `llama.cpp` is a built-in extension.

After the server is ready, Egregore runs `pi --list-models <id>` and looks for a row with the provider and the id. If no row matches, Egregore adds the model to pi's `models.json` in pi's agent directory (`PI_CODING_AGENT_DIR`, or else `~/.pi/agent`), under `providers.<provider>.models`. It builds the entry the way pi's `llama.cpp` provider does: the context window comes from `max_model_len` at `/v1/models`, and the model thinks when the `chat_template` at `/props` takes `enable_thinking`. Egregore replaces an entry with the same id, keeps the rest of the file, and writes through a symlink. Then it lists again, and refuses the launch if the model is still missing. The `[strata."<model>"]` table is the only place where the model is configured.

## See also

- [[Local coding model]]
- [[Local model resources]]
- [[Harness slots]]
