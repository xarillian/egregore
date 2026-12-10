---
summary: Label and ruleset reconciliation, repository health checks, the digest, and tuning metrics.
tags: [egregore/commands]
---
# sync, diagnose, brief, tally

Commands: `egregore sync`, `egregore diagnose`, `egregore brief`, and `egregore tally`

`sync` reconciles labels, the GitHub caller stub, and the [[Merge rule|merge rule]]. Label sync uses the App token when `[github_app]` is set. It syncs `egregore:under-specified`, `egregore:review`, `egregore:duplicate`, and `p0` to `p3` on GitHub, and also the three stage labels on GitLab and Linear. The caller stub has a review triage job only, with no `issues` trigger and no issue triage job. Regenerate stubs with `egregore sync`, or `egregore sync --workflows-only`, and delete a leftover `issue-triage.yml`.

On a GitHub repository, `sync` first retires the old stage labels, once, before label sync. On each open issue, `egregore:in-progress` sets the status In progress unless it is already In progress or In review. `egregore:implementation` or `egregore:triage` sets Todo when the status is Backlog or missing. It then deletes `egregore:triage`, `egregore:implementation`, `egregore:in-progress`, and `egregore:awaiting-decision` from the repository and prints what it moved and deleted, for example `Stage labels retired on acme/app: moved #229 to In progress; deleted egregore:triage, egregore:in-progress.` The step is idempotent and does nothing once the labels are gone. Run `sync` before you restart the daemon on a version that reads statuses, or claimed issues whose status is still Backlog drop out of the daemon's view. GitLab keeps its labels, and `sync` deletes none there. The App has no `administration` permission, so `sync` writes the merge rule only with an admin token from the environment variable that `--admin-token-env <VAR>` names. Without the flag, `sync` skips the merge rule and says which flag to pass. `diagnose` checks the manifest, reports the review size limit (`off` when `max_diff_lines = 0`), prints the [[Pickup filter]] in force as the `pickup` check (which fails when the manifest has no `[pickup]` section), reports whether the spec stage is on and where its specs go as the `spec` check (a bad `[spec]` table fails the `manifest` check), prints `[triage] on_fail` as the `triage-on-fail` check, checks the guardrails and whether they cover the protected list, classifiers, lints, manifest, and CI entry point, the classifiers and lints themselves, the triage secrets in the repository's triage environment and the merge rule (with `--repo`), the `issue-statuses` check (with `--repo`, on GitHub), where the GitHub token comes from (never the token itself), whether `betterleaks` runs (the `secret-scanner` check, which fails with the [[Secret guard]]'s install message when it is missing), each local decision model's file and command, and, for each `[[strata]]` entry, whether its `serve` program is on `PATH`, what its server serves now, and the host's available RAM against the entry's floor. The `issue-statuses` check passes when the repository's issues offer every status the workflow uses (Backlog, Todo, In progress, In review, and Done, matched without regard to case). It fails and names the missing statuses, and it skips with the reason when the statuses cannot be read. The `agent-identity` check fails when the GitHub or GitLab token egregore would use belongs to the maintainer, when `[github_app]` is invalid, or when a Linear project authenticates with a personal `LINEAR_API_KEY`, and names the fix. A valid `[github_app]` passes the GitHub side without a call. Without `[github_app]` and without `--repo`, the check skips, since it cannot ask GitHub whose token it has. On a Linear tracker, `tracker:maintainer` fails when `[tracker] maintainer` is unset. Each finding prints as `PASS`, `WARN`, `SKIP`, or `FAIL`. Only `FAIL` makes `diagnose` exit with failure. `brief` builds or sends the morning digest. `tally` prints tuning metrics from the ledger.

## See also

- [[Merge rule]]
- [[token]]
- [[Secret guard]]
- [[Morning digest]]
- [[SQLite ledger]]
- [[Decision-model lints]]
- [[Local decision models]]
- [[Local coding model]]
