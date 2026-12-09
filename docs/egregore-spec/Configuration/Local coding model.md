---
summary: The local model the pi harness runs on TECHNICOLOR, the Strata server Egregore starts for it, and the RAM it must leave the desktop.
tags: [egregore/configuration]
---
# Local coding model

The `pi` harness sends its model requests to the server at `LLAMA_BASE_URL`, which on TECHNICOLOR is a Strata server on port 8080. Egregore starts pi with `--model <model>` and `--thinking <effort>` from the routed model and effort, and leaves either flag out when it is blank. When a `[[strata]]` entry names the model, Egregore checks the server before every pi launch on it and starts the server when nothing listens. See [[Harnesses]] and [[Harness slots]].

## Machine config

```toml
[[harnesses]]
name = "pi"
daytime_slots = 1
nighttime_slots = 1
default_model = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"
default_effort = ""

[[routing]]
repo = "xarillian/egregore"
label = "egregore:implementation"
harness = "pi"
model = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"
effort = ""
```

`llama.cpp/` is the name of pi's provider for any local OpenAI-compatible server. The part after the slash is the model id that the server reports at `/v1/models`.

```toml
[[strata]]
model = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"
serve = ["strata", "launch", "--preset", "egregore-gsq-rco-iq3_xxs-256k", "--no-tui", "--yes"]
base_url = "http://127.0.0.1:8080"
ready_timeout_secs = 300
min_free_ram_gib = 12
```

| Key | Default | Meaning |
|---|---|---|
| `model` | required | The full pi model id, `<provider>/<id>`. A pi launch on exactly this model goes through the launch check. |
| `serve` | required | The argv that starts Strata and exits once the model is loaded. `strata launch --no-tui --yes` blocks for about 45 s and exits 0. |
| `base_url` | `http://127.0.0.1:8080` | The server root. Egregore reads `<base_url>/v1/models`. |
| `ready_timeout_secs` | `300` | How long `serve` and the server get to serve the model. |
| `min_free_ram_gib` | `12` | The host `MemAvailable` (from `/proc/meminfo`), in GiB, that must be free before Egregore runs `serve`. |

Egregore refuses a config in which `model` has no provider or no id, `serve` is empty, `base_url` is blank, `ready_timeout_secs` or `min_free_ram_gib` is 0, or two entries name the same model. Models that no entry names, and harnesses other than `pi`, skip the launch check.

## Launch check

Before Egregore launches pi on a `[[strata]]` model, for a dispatched agent, a spec handover, a CI or conflict repair, or the [[Demiurge]], it does these steps:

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

After the server is ready, Egregore runs `pi --list-models <id>` and looks for a row with the provider and the id. If no row matches, Egregore adds the model to pi's `models.json` in pi's agent directory (`PI_CODING_AGENT_DIR`, or else `~/.pi/agent`), under `providers.<provider>.models`. It builds the entry the way pi's `llama.cpp` provider does: the context window comes from `max_model_len` at `/v1/models`, and the model thinks when the `chat_template` at `/props` takes `enable_thinking`. Egregore replaces an entry with the same id, keeps the rest of the file, and writes through a symlink. Then it lists again, and refuses the launch if the model is still missing. The `[[strata]]` table is the only place where the model is configured.

## Strata launch

The model is Qwen4-35B-A3B in ISTA-DASLab's GSQ-RCO IQ3_XXS build (15.5 GB) with the Q8_0 n-gram table (21.8 GB), served by Strata 0.2.29.

```sh
strata launch --family qwen4-35b-a3b --model gsq-rco-iq3_xxs --model-path <folder> \
  --context 256k --kv q4_0 --parallel 1 --vision off --tune skip \
  --set kv-grow=1 --set vram-reserve-mib=3072 --set ram-keep-gib=12
```

The `egregore-gsq-rco-iq3_xxs-256k` launch preset on TECHNICOLOR saves these settings, and the `[[strata]]` entry's `serve` starts it with `strata launch --preset egregore-gsq-rco-iq3_xxs-256k --no-tui --yes`.

- **`vram-reserve-mib=3072`:** the VRAM that stays free for the desktop. A model that fills the card crashed the lock screen once (#33). This engine takes `--vram-reserve-mib` and rejects `--vram-reserve`. The `strata-q4-lite` engine behind the Compact and Balanced builds takes the reverse.
- **`ram-keep-gib=12`:** the RAM that Strata leaves free while it runs. A lower value keeps more experts resident in RAM. See [[#RAM headroom]].
- **MTP:** left on automatic. Strata loads the draft layer, and about 55% of drafted tokens were accepted.
- **`kv-grow=1`:** the KV cache grows into free VRAM as the context grows, so the reserve above is what bounds it.

## Measured speed and VRAM

Measured on an RTX 4070 Ti (12 GiB) with 31 GiB of RAM, from the engine log. Speed varies about 15% from run to run, because the engine moves experts as it learns usage. The decode rows at depth cover 98 to 152 generated tokens.

| Context | Decode | Prefill |
|---|---|---|
| Short prompt | 84 to 96 tok/s | n/a |
| 74k tokens | about 78 tok/s | about 1,960 tok/s |
| 226k tokens | about 100 tok/s | 160,547 new tokens in 64 s |

Free VRAM was 3,147 MiB with the model idle and fell to 2,866 MiB at its lowest during the 226k prefill.

The same launch with different `ram-keep-gib` values decoded at 66 (keep 6), 84 to 96 (keep 4), 121 (keep 3) and 118 tok/s (keep 2), leaving about 3.5, 2.0 and 1.9 GiB of RAM free for keep 4, 3 and 2. The table above and these figures used keep 4 or lower. [[#RAM headroom]] explains why the preset now uses 12.

## RAM headroom

On 2026-12-09 an idle server at `ram-keep-gib=4` left about 3.5 GiB of RAM free. A `cargo test` run linked with `rust-lld` at the same time, RAM and all 8 GiB of swap ran out, and the desktop crashed. A local model must leave room for a Rust build and the desktop, so two settings now guard RAM:

- **`ram-keep-gib=12` in the launch preset:** Strata keeps about this much RAM free while the model is loaded.
- **`min_free_ram_gib = 12` in `[[strata]]`:** Egregore does not start the server when `MemAvailable` is already below 12 GiB, for example during a large build.

Measured on 2026-12-09 on TECHNICOLOR, one run each, with a 227,998-token prompt (89% of the 256k context) and 256 generated tokens. The decode and prefill rates come from the engine log. Lowest `MemAvailable` was sampled every 2 s from launch to stop.

| `ram-keep-gib` | Decode, short prompt | Decode at 228k | Prefill at 228k | Lowest `MemAvailable` |
|---|---|---|---|---|
| 12 | 63 tok/s | 81 tok/s | 1,957 tok/s | 10.2 GiB |
| 10 | 88 tok/s | 80 tok/s | 2,601 tok/s | 7.4 GiB |

Both values decode at about twice the 40 tok/s target at full depth, with the same model and quantization. Keep 12 leaves 2.8 GiB more RAM for the same decode speed at depth, so the preset uses 12.

## One slot

The harness has one slot because the server has one request slot. With `--parallel 2`, one request decoded at 27 tok/s and two concurrent requests at 36 tok/s in total, against about 90 tok/s with `--parallel 1`.

An agent that waits on CI or review gives up its slot, so a second agent can use the server in the meantime. Two agents with different contexts that take turns each wait for their prompt to be read again. A 30k-token prompt takes about 10 s.

## Diagnose

`egregore diagnose` adds a `strata` check for each entry. The check fails when the first word of `serve` is not on `PATH`. Otherwise it passes and reports what `/v1/models` serves and the host `MemAvailable` against `min_free_ram_gib`. When nothing listens and RAM is below the floor, the detail says that a launch would be refused. See [[sync, diagnose, brief, tally]].

## See also

- [[Harnesses]]
- [[Harness slots]]
- [[Local decision models]]
