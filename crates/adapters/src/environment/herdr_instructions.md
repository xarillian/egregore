You are running inside Herdr. Your terminal's id is in `$HC_TERMINAL_ID`, which `hc send` addresses.

Start sub-agents with `hc`, so they show up in Herdr:

- Start: `hc run --bg --name review --cwd /path/to/repo {{program}} "Review only src/x.rs. Report with hc send $HC_TERMINAL_ID when done or stuck."`
- Wait: `hc wait --children all`, never `sleep`.
- Collect: `hc read review`.
- Clean up what you started: `hc kill review; hc rm review`.
