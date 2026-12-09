---
summary: "The [demiurge] table and the model fallback chain."
tags: [egregore/demiurge]
---
# Demiurge configuration

When `[demiurge]` is set in `~/.config/egregore/config.toml`, each daemon pass launches `egregore-demiurge` if none is live. When `[demiurge].harness` is omitted, the fallback chain defaults to `antigravity` (`gemini-pro-orchestrator-neon`), then `claude` (`fable`, `opus`). When `harness` is set explicitly, `claude` defaults to `["fable", "opus"]`, `antigravity` defaults to `["gemini-pro-orchestrator-neon"]`, and `pi` or any other harness must declare `[demiurge.models.<harness>]` or `egregore diagnose` fails.

Model entries may be a model string or `{ model = "...", mode = "..." }`. Only a real rate-limit or usage-allowance refusal cools a model down in `model_cooldowns` and falls back to the next candidate. A start timeout fails without cooling the model down.

```toml
[demiurge]
effort = "high"
review_passes = ["/simplify", "/code-review medium"]
thorough_priorities = ["p0"]
spec_review_minutes = 15
watch_minutes = 15
```

## See also

- [[Demiurge]]
- [[Spec review gate]]
- [[Project manifest]]
