---
summary: How the demiurge reviews a spec before hand-over, and the review passes implementing prompts carry.
tags: [egregore/demiurge]
---
# Spec review gate

- **Spec review:** After `egregore spec submit`, `SpecHandover` sends one review request to `egregore-demiurge` and waits until `egregore spec review <issue> --approve` or `--revise <file>` runs. `--revise` replaces the spec before hand-over, in the issue's spec section, the spec file, or both, as the project's `[spec] destination` says. `--approve` reads the spec from the issue, or from the file when the issue has none. When no demiurge is live, or none answers within the manifest's `[spec] review_minutes` (default `15`), hand-over proceeds and logs why.
- **Review passes:** When the machine runs a demiurge, implementing prompts tell the agent to run the manifest's `[review] passes` in order on its branch's whole change against the default branch, and fix what they find, before it opens the pull request. Any issue whose priority or label matches `[review] thorough_priorities` swaps the `/code-review` level for `xhigh`.

## See also

- [[Demiurge]]
- [[Spec stage]]
- [[spec submit]]
