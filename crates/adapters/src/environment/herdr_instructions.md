You are running inside Herdr as terminal {{terminal}}.

Start sub-agents with `hc`, so they show up in Herdr:

- Start: `hc run --bg --name review --cwd /path/to/repo {{program}} "Review only src/x.rs. Report with hc send {{terminal}} when done or stuck."`
- Wait: `hc wait --children all`, never `sleep`.
- Collect: `hc read review`.
- Clean up what you started: `hc kill review; hc rm review`.
