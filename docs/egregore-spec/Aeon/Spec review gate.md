---
summary: How the aeon reviews a spec before hand-over, and the review passes implementing prompts carry.
tags: [egregore/aeon]
---
# Spec review gate

- **Spec review:** After `egregore spec submit`, `SpecHandover` sends one review request to `egregore-aeon` and waits until `egregore spec review <issue> --approve` or `--revise <file>` runs. `--approve` reads the spec from the issue's worktree spec file, and `--revise` replaces that worktree file before hand-over without touching the issue description. When no aeon is live, or none answers within the manifest's `[spec] review_minutes` (default `15`), hand-over proceeds and logs why.
- **Review passes:** When the machine runs an aeon, implementing prompts tell the agent to run the manifest's `[review] passes` in order on its branch's whole change against the default branch, and fix what they find, before it opens the pull request. Any issue whose priority or label matches `[review] thorough_priorities` swaps the `/code-review` level for `xhigh`.

## See also

- [[Aeon]]
- [[Spec stage]]
- [[spec submit]]
