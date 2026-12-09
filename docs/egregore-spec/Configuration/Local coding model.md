---
summary: The local model the pi harness runs on TECHNICOLOR, the Strata launch that serves it, and what it costs the desktop.
tags: [egregore/configuration]
---
# Local coding model

The `pi` harness sends its model requests to the server at `LLAMA_BASE_URL`, which on TECHNICOLOR is a Strata server on port 8080. Egregore does not start that server. The maintainer starts it from a Strata launch preset before the daemon dispatches a local run. See [[Harnesses]] and [[Harness slots]].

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

## Strata launch

The model is Qwen4-35B-A3B in ISTA-DASLab's GSQ-RCO IQ3_XXS build (15.5 GB) with the Q8_0 n-gram table (21.8 GB), served by Strata 0.2.29.

```sh
strata launch --family qwen4-35b-a3b --model gsq-rco-iq3_xxs --model-path <folder> \
  --context 256k --kv q4_0 --parallel 1 --vision off --tune skip \
  --set kv-grow=1 --set vram-reserve-mib=3072 --set ram-keep-gib=4
```

- **`vram-reserve-mib=3072`:** the VRAM that stays free for the desktop. A model that fills the card crashed the lock screen once (#33). This engine takes `--vram-reserve-mib` and rejects `--vram-reserve`. The `strata-q4-lite` engine behind the Compact and Balanced builds takes the reverse.
- **`ram-keep-gib=4`:** the RAM that stays free. It is the setting that moves speed most, because a lower value keeps more experts resident in RAM. Without it Strata ran this model at about 66 tok/s.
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

The same launch with different `ram-keep-gib` values decoded at 66 (keep 6), 84 to 96 (keep 4), 121 (keep 3) and 118 tok/s (keep 2), leaving about 3.5, 2.0 and 1.9 GiB of RAM free for keep 4, 3 and 2. Keep 4 gives up some speed to leave the machine 3.5 GiB of RAM.

## One slot

The harness has one slot because the server has one request slot. With `--parallel 2`, one request decoded at 27 tok/s and two concurrent requests at 36 tok/s in total, against about 90 tok/s with `--parallel 1`.

An agent that waits on CI or review gives up its slot, so a second agent can use the server in the meantime. Two agents with different contexts that take turns each wait for their prompt to be read again. A 30k-token prompt takes about 10 s.

## See also

- [[Harnesses]]
- [[Harness slots]]
- [[Local decision models]]
