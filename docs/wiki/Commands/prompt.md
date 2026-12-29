---
summary: Lists every prompt Egregore sends to a model, and prints one.
tags: [egregore/commands]
---
# prompt

Usage: `egregore prompt list` and `egregore prompt show <name>`

`list` prints each prompt's name, who reads it, when it is sent, what it does, and its file. `show` prints one template with its `{{placeholders}}` unfilled. A prompt's name is its file name without `.md`, and `show` accepts it in any letter case.

The list is `PROMPTS` in `crates/config/src/prompts.rs`. A unit test fails when a Markdown file under `crates/factory/`, `crates/harness/`, `crates/swarm/`, or `oneironautics/` source directories is missing from it. The test that matches each role's baseline skills to its prompts reads the same list. See [[Agent environments]].

Skills, slash commands, classifiers, and lints are not in the list. They live in `skills/`, `commands/`, `.agents/classifiers/`, and `.agents/lints/`. The [[Templates|templates]] a person can edit are not in it either. `egregore template show` prints them, and a unit test fails when a prompt, skill, or slash command names a heading of one.

## See also

- [[hook]]
- [[Agent environments]]
- [[Shared skills]]
