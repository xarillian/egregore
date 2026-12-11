---
summary: The steps Egregore takes before it launches pi on a Strata-served model, and how it makes pi list that model.
tags: [egregore/configuration]
---
# Strata launch check

This note covers the check that runs before every pi launch on a model that a `[strata."<model>"]` table names. [[Local coding model]] holds the table's keys.

## Launch check

Before Egregore launches pi on a model with a `[strata."<model>"]` table, for a dispatched agent, a spec handover, a CI or conflict repair, or the [[Demiurge]], it does these steps:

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

## Catalog refresh

pi must list the model before it starts on it. Otherwise pi resolves `--model` against its stored catalog, does not find the model, and starts on its default model. pi keeps the `llama.cpp` catalog in `~/.pi/agent/models-store.json`, which can keep an old entry. For example, it listed `qwen4-35b-a3b-balanced` at 131K after the server had moved to the GSQ-RCO build. `pi update --models` does not refresh that catalog in pi 1.8.0, because it refreshes catalogs without loading extensions, and `llama.cpp` is a built-in extension.

After the server is ready, Egregore runs `pi --list-models <id>` and looks for a row with the provider and the id. If no row matches, Egregore adds the model to pi's `models.json` in pi's agent directory (`PI_CODING_AGENT_DIR`, or else `~/.pi/agent`), under `providers.<provider>.models`. It builds the entry the way pi's `llama.cpp` provider does: the context window comes from `max_model_len` at `/v1/models`, and the model thinks when the `chat_template` at `/props` takes `enable_thinking`. Egregore replaces an entry with the same id, keeps the rest of the file, and writes through a symlink. Then it lists again, and refuses the launch if the model is still missing. The `[strata."<model>"]` table is the only place where the model is configured.

## See also

- [[Local coding model]]
- [[Local model resources]]
- [[Harness slots]]
