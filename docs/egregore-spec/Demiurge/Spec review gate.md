---
summary: How the demiurge reviews a spec before hand-over, and the review passes implementing prompts carry.
tags: [egregore/demiurge]
---
# Spec review gate

- **Spec review:** After `egregore spec submit`, `SpecHandover` sends one review request to `egregore-demiurge` and waits until `egregore spec review <issue> --approve` or `--revise <file>` runs. `--revise` replaces the issue's spec section before hand-over. When no demiurge is live, or none answers within `spec_review_minutes`, hand-over proceeds and logs why.
- **Review passes:** Implementing prompts tell the agent to run `[demiurge].review_passes` in order on its branch's whole change against the default branch, and fix what they find, before it opens the pull request. Any issue whose priority or label matches `thorough_priorities` swaps the `/code-review` level for `xhigh`.

## See also

- [[Demiurge]]
- [[Spec stage]]
- [[spec submit]]
