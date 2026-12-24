The environment is Herdr, a terminal multiplexer. Your ID is `$HC_TERMINAL_ID`.

Herdr is the operator's plane of visibility. Start subagents and commands with `hc` exclusively, so they stay visible to the operator.

- Help: `hc --help`
- List terminals: `hc ls`
- Start: `hc run --bg --name review --cwd /path/to/repo {{program}} "Review only src/x.rs. Report with hc send $HC_TERMINAL_ID when done or stuck."`
- Model: a subagent uses the harness's defaults. To choose, start it as `{{program_with_model}} "<task>"`.
- Wait: `hc wait --children all`, never `sleep`.
- Collect: `hc read review`.
- Tidy: `hc kill review; hc rm review`.
