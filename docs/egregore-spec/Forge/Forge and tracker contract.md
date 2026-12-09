---
summary: How Egregore reads GitHub, GitLab, and Linear, and where its GitHub token comes from.
tags: [egregore/forge]
---
# Forge and tracker contract

Egregore reads forge and tracker state directly: GitHub or GitLab for code, and GitHub, GitLab, or Linear for issues.

Every command that calls GitHub takes its token from `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth token --hostname github.com`, and runs `gh` at most once per process. The daemon and the agents it launches find the token the same way, so neither needs a token variable when the machine has a `gh` login.

## See also

- [[Labels]]
- [[Native GitHub metadata]]
- [[Merge rule]]
- [[Project manifest]]
