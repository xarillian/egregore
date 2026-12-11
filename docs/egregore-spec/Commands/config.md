---
summary: Rewrites the machine config and the project manifest when Egregore stops reading a key or changes its shape.
tags: [egregore/commands]
---
# config

Usage:
- `egregore config migrate [--write] [--config <path>] [--manifest <path>]`

`egregore config migrate` rewrites the keys that Egregore no longer reads. It reads the machine config at `~/.config/egregore/config.toml`, the `.agents/egregore.toml` of the checkout that holds the current directory, and the `.agents/egregore.toml` of each project the machine config lists. `--config` and `--manifest` name other files. The command leaves rewritten manifests uncommitted.

Without `--write`, the command prints one sentence for each change and writes nothing. With `--write`, it also writes each changed file. The rewrite keeps the file's layout, its permissions, and the comments away from the keys it rewrites. A `[[projects]]`, `[[harnesses]]`, or `[[strata]]` entry keeps its comments on its new table, and `[[routing]]` keeps its comments in the commented-out block. The other rewrites keep at most the comment at the end of a moved value's line, so move any other comments on those keys yourself. When the file is a symlink, as it is when a dotfiles repository holds it, the command writes the file that the link points to, so the link stays a link.

The command checks that each rewritten file loads before it prints the changes. A rewrite can move a value from one file to the other, so the command migrates the files together. When any file cannot migrate, the command prints the reason, writes no file, and exits with failure.

Config loading refuses a removed key. The error names the replacement and ends with "Run `egregore config migrate` to rewrite the file". Until you run the command, `egregore diagnose` fails its `machine-config` or `manifest` check.

## Rewrites

The command applies these rewrites:

| File | Removed key | Rewrite |
|---|---|---|
| Machine config | `[[projects]]` | A `[projects."<owner>/<repo>"]` table named by the entry's `repo`, in the entry's place |
| Machine config | `[[harnesses]]` | A `[harnesses.<name>]` table named by the entry's `name`, in the entry's place |
| Machine config | `[[strata]]` | A `[strata."<model>"]` table named by the entry's `model`, in the entry's place |
| Machine config | `[[routing]]` | Commented out at the end of the file. Role pools have no issue type or label matchers, so you rewrite the entries as `[[role_slots]]` pools yourself. See [[Usage optimization]]. |
| Machine config | `digest_hour` | Moved to `[digest] hour`. When `[digest] hour` is already set, it took precedence, and the command deletes `digest_hour`. |
| Machine config | `worktree_base_dir` | Deleted. No code read it. |
| Machine config | `[demiurge] harness` and `[demiurge.models]` | One `[[role_slots]]` entry with `role = "demiurge"` for each model of the chain the keys chose, in order, with one daytime and one nighttime slot. The command drops a model whose harness has no `[harnesses.<name>]` table and names it. When it would drop every model, it refuses the file and names them, so you add a harness table or `demiurge` entries yourself. When `demiurge` entries already exist, they set the chain, and the command deletes the keys. A harness other than `claude` or `antigravity` without `[demiurge.models]` has no chain, so the command refuses the file. See [[Demiurge configuration]]. |
| Machine config | `ci_repair_delay_minutes`, `max_ci_repair_attempts`, and `[demiurge]` `review_passes`, `thorough_priorities`, and `spec_review_minutes` | Moved to `[ci] repair_delay_minutes`, `[ci] max_repair_attempts`, `[review] passes`, `[review] thorough_priorities`, and `[spec] review_minutes` in every manifest the command migrates. A manifest that already sets the key keeps its own value. A key that set its default is deleted, since every manifest already gets the default. Without a manifest to receive a value other than the default, the command refuses the files. |
| Manifest | `[tracker] project` | Moved to `[pickup] project`. On GitLab, `[pickup]` has no project filter, so the command refuses the file and you set `[pickup] labels` or `raw` yourself. |
| Manifest | `[tracker] assignee` | Moved to `[pickup] assignee` as a one-item list |
| Manifest | A `~/` or `/` path under `[agents.<role>]` | Moved to the same key of `[agents.<role>]` in the machine config, once, where it applies to the role in every project. A manifest table that the move leaves empty is deleted. Without a machine config, the command refuses the files. |

The command also rewrites a list written inline, such as `projects = [{ repo = "a/b", path = "/r" }]`. Its tables go to the end of the file, since a table cannot sit among the top-level keys. An inline list loses the comments between its elements.

The daemon reads keyed tables in file order. The order of the `[harnesses.<name>]` tables still sets the order of a role pool that has no `[[role_slots]]` entries.

## See also

- [[Demiurge configuration]]
- [[Usage optimization]]
- [[Pickup filter]]
- [[sync, diagnose, brief, tally]]
