---
summary: The local model the pi harness runs on TECHNICOLOR, the Strata config keys, and the diagnose check.
tags: [egregore/configuration]
---
# Local coding model

The `pi` harness sends its model requests to the server at `LLAMA_BASE_URL`, which on TECHNICOLOR is a Strata server on port 8080. Egregore starts pi with `--model <model>` and `--thinking <effort>` from the role pool entry's model and effort, and leaves either flag out when it is blank. When a `[strata."<model>"]` table names the model, Egregore checks the server before every pi launch on it and starts the server when nothing listens. The launch steps are in [[Strata launch check]], and the RAM and speed figures are in [[Local model resources]]. See also [[Harnesses]] and [[Harness slots]].

## Machine config

```toml
[harnesses.pi]
daytime_slots = 1
nighttime_slots = 1
default_model = "llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"
default_effort = ""

[[role_slots]]
role = "implementation"
harness = "pi"
daytime_slots = 1
nighttime_slots = 1
```

The `implementation` entry takes the harness's `default_model`, so every implementing agent runs on the local model. See role pools in [[Harness slots]].

`llama.cpp/` is the name of pi's provider for any local OpenAI-compatible server. The part after the slash is the model id that the server reports at `/v1/models`.

```toml
[strata."llama.cpp/qwen4-35b-a3b-gsq-rco-iq3_xxs"]
serve = ["strata", "launch", "--preset", "egregore-gsq-rco-iq3_xxs-256k", "--no-tui", "--yes"]
base_url = "http://127.0.0.1:8080"
ready_timeout_secs = 300
min_free_ram_gib = 12
stop = ["strata", "launch", "--stop", "--preset", "egregore-gsq-rco-iq3_xxs-256k"]
idle_stop_minutes = 30
```

| Key | Default | Meaning |
|---|---|---|
| The table's key | required | The full pi model id, `<provider>/<id>`. A pi launch on exactly this model goes through the launch check. |
| `serve` | required | The argv that starts Strata and exits once the model is loaded. `strata launch --no-tui --yes` blocks for about 45 s and exits 0. |
| `base_url` | `http://127.0.0.1:8080` | The server root. Egregore reads `<base_url>/v1/models`. |
| `ready_timeout_secs` | `300` | How long `serve` and the server get to serve the model. |
| `min_free_ram_gib` | `12` | The host `MemAvailable` (from `/proc/meminfo`), in GiB, that must be free before Egregore runs `serve`. |
| `stop` | none | The argv that stops a server that `serve` started. Without it, Egregore leaves every server running. See [[Strata launch check]]. |
| `idle_stop_minutes` | `30` | The minutes a server that Egregore started may go unused before the running daemon stops it. `0` keeps the server while the daemon runs. |

Egregore refuses a config in which `model` has no provider or no id, `serve` is empty, `base_url` is blank, `ready_timeout_secs` or `min_free_ram_gib` is 0, `stop` is set but names no program, or two entries name the same model. Models that no entry names, and harnesses other than `pi`, skip the launch check.

## Diagnose

`egregore diagnose` adds a `strata` check for each entry. The check fails when the first word of `serve` is not on `PATH`. Otherwise it passes and reports what `/v1/models` serves and the host `MemAvailable` against `min_free_ram_gib`. When nothing listens and RAM is below the floor, the detail says that a launch would be refused. See [[sync, diagnose, brief, tally]].

## See also

- [[Strata launch check]]
- [[Local model resources]]
- [[Harnesses]]
- [[Harness slots]]
- [[Local decision models]]
