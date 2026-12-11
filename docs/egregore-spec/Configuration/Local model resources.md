---
summary: The Strata launch settings for the local model, its measured speed, the RAM it must leave the desktop, and why it has one slot.
tags: [egregore/configuration]
---
# Local model resources

This note covers what the local model costs the machine. [[Local coding model]] holds the config keys and [[Strata launch check]] holds the launch steps.

## Strata launch

The model is Qwen4-35B-A3B in ISTA-DASLab's GSQ-RCO IQ3_XXS build (15.5 GB) with the Q8_0 n-gram table (21.8 GB), served by Strata 0.2.29.

```sh
strata launch --family qwen4-35b-a3b --model gsq-rco-iq3_xxs --model-path <folder> \
  --context 256k --kv q4_0 --parallel 1 --vision off --tune skip \
  --set kv-grow=1 --set vram-reserve-mib=3072 --set ram-keep-gib=12
```

The `egregore-gsq-rco-iq3_xxs-256k` launch preset on TECHNICOLOR saves these settings, and the `[strata."<model>"]` table's `serve` starts it with `strata launch --preset egregore-gsq-rco-iq3_xxs-256k --no-tui --yes`.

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
- **`min_free_ram_gib = 12` in `[strata."<model>"]`:** Egregore does not start the server when `MemAvailable` is already below 12 GiB, for example during a large build.

Measured on 2026-12-09 on TECHNICOLOR, one run each, with a 227,998-token prompt (89% of the 256k context) and 256 generated tokens. The decode and prefill rates come from the engine log. Lowest `MemAvailable` was sampled every 2 s from launch to stop.

| `ram-keep-gib` | Decode, short prompt | Decode at 228k | Prefill at 228k | Lowest `MemAvailable` |
|---|---|---|---|---|
| 12 | 63 tok/s | 81 tok/s | 1,957 tok/s | 10.2 GiB |
| 10 | 88 tok/s | 80 tok/s | 2,601 tok/s | 7.4 GiB |

Both values decode at about twice the 40 tok/s target at full depth, with the same model and quantization. Keep 12 leaves 2.8 GiB more RAM for the same decode speed at depth, so the preset uses 12.

## One slot

The harness has one slot because the server has one request slot. With `--parallel 2`, one request decoded at 27 tok/s and two concurrent requests at 36 tok/s in total, against about 90 tok/s with `--parallel 1`.

An agent that waits on CI or review gives up its slot, so a second agent can use the server in the meantime. Two agents with different contexts that take turns each wait for their prompt to be read again. A 30k-token prompt takes about 10 s.

## See also

- [[Local coding model]]
- [[Strata launch check]]
- [[Harness slots]]
