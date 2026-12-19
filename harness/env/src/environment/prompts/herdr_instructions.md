The environment is Herdr, a terminal multiplexer. Your ID is `$HC_TERMINAL_ID`.

Herdr is the operator's plane of visibility. Start subagents and commands with `hc` so they stay visible to the operator.

- Start: `hc run --bg --name review --cwd /path/to/repo {{program}} "Review only src/x.rs. Report with hc send $HC_TERMINAL_ID when done or stuck."`
- Wait: `hc wait --children all`, never `sleep`.
- Collect: `hc read review`.
- Clean up what you started: `hc kill review; hc rm review`.
