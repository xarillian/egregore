---
summary: Rewrites the machine config and the project manifest when Egregore stops reading a key or changes its shape, prints their keys, values, and schemas, and has an agent propose a project's settings.
tags: [egregore/commands]
---
# config

Usage:
- `egregore config migrate [--write] [--config <path>] [--manifest <path>]`
- `egregore config show [<prefix>] [--config <path>] [--manifest <path>]`
- `egregore config schema <machine|manifest|archon>`
- `egregore config explain <key> [--config <path>] [--manifest <path>]`
- `egregore config propose <folder> --questions <json> [--config <path>]`

`egregore config migrate` rewrites the keys that Egregore no longer reads. It reads the machine config at `~/.config/egregore/config.toml`, the `.agents/egregore.toml` of the checkout that holds the current directory, and the `.agents/egregore.toml` of each project the machine config lists. `--config` and `--manifest` name other files. The command leaves rewritten manifests uncommitted.

Without `--write`, the command prints one sentence for each change and writes nothing. With `--write`, it also writes each changed file. The rewrite keeps the file's layout, its permissions, and the comments away from the keys it rewrites. A `[[projects]]`, `[[harnesses]]`, or `[[strata]]` entry keeps its comments on its new table, and `[[routing]]` keeps its comments in the commented-out block. The other rewrites keep at most the comment at the end of a moved value's line, so move any other comments on those keys yourself. When the file is a symlink, as it is when a dotfiles repository holds it, the command writes the file that the link points to, so the link stays a link.

The command checks that each rewritten file loads before it prints the changes. A rewrite can move a value from one file to the other, so the command migrates the files together. When any file cannot migrate, the command prints the reason, writes no file, and exits with failure.

Config loading refuses a removed key. The error names the replacement and ends with "Run `egregore config migrate` to rewrite the file". Until you run the command, `egregore diagnose` fails its `machine-config` or `manifest` check.

The command does not rewrite `[review] min_probability` or `[defaults.review] min_probability`. The error for these keys names `[triage] thresholds` and `[review] thresholds`, and you write the lists yourself (see [[triage review#Thresholds]] and [[triage issue#Thresholds]]).

## Rewrites

The command applies these rewrites:

| File | Removed key | Rewrite |
|---|---|---|
| Machine config | `[[projects]]` | A `[projects."<owner>/<repo>"]` table named by the entry's `repo`, in the entry's place |
| Machine config | `[[harnesses]]` | A `[harnesses.<name>]` table named by the entry's `name`, in the entry's place |
| Machine config | `[[strata]]` | A `[strata."<model>"]` table named by the entry's `model`, in the entry's place |
| Machine config | `[[routing]]` | Commented out at the end of the file. Role pools have no issue type or label matchers, so you rewrite the entries as `[[role_slots]]` pools yourself. See [[Usage optimization]]. |
| Machine config | `worktree_base_dir` | Deleted. No code read it. |
| Machine config | `[demiurge] harness` and `[demiurge.models]` | One `[[role_slots]]` entry with `role = "aeon"` for each model of the chain the keys chose, in order, with one daytime and one nighttime slot. The command drops a model whose harness has no `[harnesses.<name>]` table and names it. When it would drop every model, it refuses the file and names them, so you add a harness table or `aeon` entries yourself. When `aeon` (or legacy `demiurge`) entries already exist, they set the chain, and the command deletes the keys. A harness other than `claude` or `antigravity` without `[demiurge.models]` has no chain, so the command refuses the file. See [[Aeon configuration]]. |
| Machine config | `ci_repair_delay_minutes`, `max_ci_repair_attempts`, and `[demiurge]` `review_passes` and `thorough_priorities` | Moved to `[ci] repair_delay_minutes`, `[ci] max_repair_attempts`, `[review.passes]`, and `[review] thorough_priorities` in every manifest the command migrates. A manifest that already sets the key keeps its own value. A key that set its default is deleted, since every manifest already gets the default. An entry of `thorough_priorities` from `p0` to `p3` becomes the manifest's own name for that priority. Without a manifest to receive a value other than the default, the command refuses the files. `review_passes` goes to the harnesses that the row for a `passes` list names, except those that `[review.passes]` already sets. |
| Either file | `passes` as one list, under `[review]` in the manifest or `[defaults.review]` in the machine config | Rewritten as `[review.passes]` or `[defaults.review.passes]`, with a list for each harness. If any step starts with `/`, the list goes to `claude` only, and `antigravity` and `pi` get their defaults, since the command may not exist there. Otherwise all three keys get the list, so an empty list still means no self-review. |
| Either file | `[demiurge] spec_review_minutes` and `[spec] review_minutes` | Deleted. A spec waits until it is approved or denied. See [[Spec review gate]]. |
| Machine config | `[demiurge]` | Renamed to `[aeon]` in place, keeping comments and a bare header. Refused if `[aeon]` already exists. |
| Machine config | `[aeon] show = "demiurge"` or `[demiurge] show = "demiurge"` | Changed to `show = "aeon"`. |
| Machine config | `[[role_slots]]` with `role = "demiurge"` | Changed to `role = "aeon"` (table and inline array forms). |
| Either file | `[agents.demiurge]` | Renamed to `[agents.aeon]` in place, keeping nested subtables and comments. Refused if `[agents.aeon]` already exists. |
| Manifest | `[tracker] project` | Moved to `[pickup] project`. On GitLab, `[pickup]` has no project filter, so the command refuses the file and you set `[pickup] labels` or `raw` yourself. |
| Manifest | `[tracker] assignee` | Moved to `[pickup] assignee` as a one-item list |
| Manifest | `[labels] priority_0` to `priority_3` | One list, `[labels] priority`, in the place of the first old key, with the comments of all four above it. A key that was missing gives its old default, `p0` to `p3`. In `[review] thorough_priorities`, `p0` to `p3` become the names at those positions. When `[labels] priority` is already set, the command only deletes the old keys. On Linear, it deletes them, and `[pickup] priority` and `[review] thorough_priorities` get Linear's names. See [[Labels#Priorities]]. |
| Manifest | On Linear, `p0` to `p3` in `[pickup] priority` or `[review] thorough_priorities` | `Urgent`, `High`, `Medium`, and `Low`, by position |
| Manifest | `[spec] destination` | Deleted. Specs live in `egregore.db` (`specs` table) owned by `divining`. |
| Either file | No `#:schema` first line | A first line `#:schema https://raw.githubusercontent.com/xarillian/egregore/main/schemas/<file>.schema.json`, where `<file>` is `machine` or `manifest`. Taplo and Tombi read the line and validate the file against the schema. |
| Machine config | `[archons.<name>]` `memory_max`, `cpu_quota`, and `tasks_max` | Deleted. A share is a part of one machine, so the command converts no value. It prints each old value and names `memory_share` for `memory_max` and `cpu_share` for `cpu_quota`. Until you set one, only the shared limit applies to the archon. `tasks_max` has no replacement. See [[Usage optimization#CPU and memory limits]]. |
| Manifest | A `~/` or `/` path under `[agents.<role>]` | Moved to the same key of `[agents.<role>]` in the machine config, once, where it applies to the role in every project. A manifest table that the move leaves empty is deleted. Without a machine config, the command refuses the files. |
| Machine config | `[archons.<name>]` `handoff_max_tokens` and `handoff_warn_tokens` | `handoff_max_tokens` becomes `context_limit`, in the same place. When a harness or model that the archon runs on does not accept the value, the command writes the nearest accepted value and prints both and the reason. It deletes `handoff_warn_tokens`, which nothing replaces. When `context_limit` is already set, it deletes both keys. See [[Harnesses#Context limit]]. |
| Machine config | `[archons.<name>.budget]` `max_wakes_per_day` | Moved to `agent_wakes_per_day` in `[archons.<name>]`, where it now counts only wakes by other agents. If `agent_wakes_per_day` is already set, the old key is deleted. See [[Usage optimization#Agent wake limit]]. |
| Machine config | `[archons.<name>.budget]` `max_writes_per_hour`, `max_turn_secs`, `max_budget_usd`, or an empty `budget` table | Deleted. They have no replacement. Hung turns are stopped by the stall window instead. See [[Stall watch#Archons]]. |

The command also rewrites a list written inline, such as `projects = [{ repo = "a/b", path = "/r" }]`. Its tables go to the end of the file, since a table cannot sit among the top-level keys. An inline list loses the comments between its elements.

The daemon reads keyed tables in file order. The order of the `[harnesses.<name>]` tables still sets the order of a role pool that has no `[[role_slots]]` entries.

## Show

`egregore config show` prints every effective key of the machine config and the project manifest, one per line. Each line ends with the file and line that set the value, or `default` when no file sets it. A manifest key that the project inherits names its line in the machine config, under `[defaults]`. In a sandbox, `show` and `explain` read the `[defaults]` from the file that `EGREGORE_MANIFEST_DEFAULTS` names (see [[Servitor sandbox]]), and name its line. When the machine config does not load, the manifest keys are shown without defaults and a note says why. Machine keys start with `machine.` and manifest keys with `manifest.`. The first lines name the files the command read.

The command also prints the [[Archons|archon]] files. The keys of a machine file start with `machine.archons.<name>.`, and those of a project file with `project.archons.<full name>.`. A default that depends on the project, such as `read_only_paths`, prints as the daemon applies it. A file that does not load gets a `#` line with the reason, and the other files still print.

```text
$ egregore config show aeon
# machine config: /home/maintainer/.config/egregore/config.toml
# project manifest: /home/maintainer/dev/projects/egregore/.agents/egregore.toml
machine.aeon.effort = "low"                                         # ~/.config/egregore/config.toml:74
machine.aeon.watch_minutes = 15                                     # default
resolved.roles.aeon[0] = antigravity/gemini-4-neon-low, effort low  # ~/.config/egregore/config.toml:51
```

A prefix keeps the keys whose dotted segments start with it, so `aeon` matches `aeon.effort` but not `aeon_x`. A prefix that starts with `machine.`, `project.`, `manifest.`, or `resolved.` matches only that namespace. Without a namespace, the prefix matches keys in all of them. When no key matches, the command exits with failure.

The `resolved.roles` lines give each role's pool after harness defaults apply: harness and model, effort, and daytime and nighttime slots. An entry from `[[role_slots]]` names the entry's line. A role without entries draws from every harness, and each of those entries names its `[harnesses.<name>]` table. The aeon's lines give its model chain, and so do an archon's, which name the `harness` line of the archon when that chose the harness. A prefix that names a role or an archon, such as `aeon`, also prints its pool.

A key under a table the file leaves out prints its default, with two exceptions:

- In the machine config, an optional table such as `[aeon]`, `[decision]`, `[notify]`, or `[github_app]` turns its feature on by being present. Without the table, the command prints none of its keys.
- An empty default such as `[]` under a missing table prints nothing.

The command reads the machine config even when it does not load, such as before `egregore config migrate`. It then prints the keys the file sets and notes that it cannot resolve the pools.

## Schema and explain

`egregore config schema machine`, `egregore config schema manifest`, and `egregore config schema archon` print the JSON Schema of each kind of file. Egregore generates the schema from the types that parse the file, so the schema lists every key Egregore reads, with its type, default, allowed values, and description. A default that holds for only one forge or tracker kind, such as the GitLab host or a Linear state, is not a schema default. The key's description gives it instead. The repository commits the output as `schemas/machine.schema.json`, `schemas/manifest.schema.json`, and `schemas/archon.schema.json`, and a unit test fails when one of them is stale.

`egregore config explain <key>` prints a key's description, type, default, and allowed values, then those of every key under it. Write the key as dotted TOML, such as `aeon.watch_minutes` or `projects."owner/repo".path`. A key the file chooses, such as the repository under `[projects]`, matches any name. A list entry's key matches with or without its `[]`, so `role_slots.role` and `role_slots[].role` name the same key. A table lists its keys, so `explain review` prints every key of `[review]`, and `explain projects."owner/repo"` prints every key of a project. When both files have the key, as `agents.spec.skills` is, the command prints both. When no key of either file starts with the given segments, the command exits with failure.

Below each key's description, `explain` prints the value in force and its source, as `show` names it:

```text
In force: review.max_diff_lines = 800  # ~/.config/egregore/config.toml:12
```

For a key of an archon, write `archons.<name>.<key>`, whichever file defines the archon.

A key that no file sets and that has no default, or a file that does not load, gets a line that says why there is no value. The documentation still prints.

[[Machine config]] and [[Project manifest]] list every key in a table generated from the same schema.

## Propose

`egregore config propose <folder>` starts an agent that reads the project at `<folder>` and proposes answers to questions about its settings. The Setup panel of [[Desktop window#Setup]] runs it. The command writes no setting. The folder must be in a Git repository, and the project does not have to be in the machine config.

```text
$ egregore config propose . --questions '[{"id": "tracker", "question": "Where do its issues live?", "answers": ["GitHub", "Linear"]}]'
{"proposals":[{"id":"tracker","answer":"GitHub","reason":"The origin remote is on github.com."}]}
```

A question that the project shows no evidence for has no proposal. The command drops a proposal that it cannot read, one for a question that you did not ask, one whose answer is not in `answers`, and every proposal after the first for one question.

- **Input:** the agent gets the remotes without their user information, the first 400 tracked files, and the last 30 commits. It reads the project's files itself. All of it goes to the provider of the model.
- **Model:** the command tries the `spec` entries of the role pool in order, without those that have no slots by day or by night. It moves to the next entry after an error, a refusal, or a rate limit. The run takes no slot. All entries together have 4 minutes. A second run on the same machine waits for the first one within its own 4 minutes, because both use the folder `archons/setup.agent`. The command empties that folder before each model starts, so a run that did not wait would delete the folder of the first.
- **Sandbox:** the project is read-only, and the agent has no board. It gets the sign-in of the harness that runs and of no other. See [[Servitor sandbox#The archon sandbox]].

When no model answers, the command prints the last reason and exits with failure.

## See also

- [[Machine config]]
- [[Project manifest]]

- [[Aeon configuration]]
- [[Usage optimization]]
- [[Pickup filter]]
- [[sync, diagnose, tally]]
