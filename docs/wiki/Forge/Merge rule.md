---
summary: The ruleset that blocks merges until review triage passes, and how sync and diagnose handle it.
tags: [egregore/forge]
---
# Merge rule

GitHub blocks a merge while review triage does not pass, for everyone except the maintainer.

Agents never merge their own pull requests, whatever their harness. The daemon merges a pull request once review triage passes it on a head built on the default branch tip, by the method `[review] auto_merge` names. See [[Merge queue|Merging, branch updates, and conflicts]]. The maintainer merges by hand, past a hold too.

- **The rule:** a ruleset that applies to the default branch requires the `Review triage` status from the app that posts it. A status that anyone else posts under the same name does not satisfy a rule that names an app. `[review] runs` and the machine's `identity` decide the source:

  | Forge | `runs` | The rule accepts the status from |
  |---|---|---|
  | GitHub | `"ci"` | GitHub Actions |
  | GitHub | `"daemon"`, as the servitor | The App in `[github_app]` |
  | GitHub | `"daemon"`, as the operator | Anyone, because a person's token belongs to no app |
  | Forgejo | either | Anyone, because Forgejo rules name no source |

  An agent's own App token cannot post a status, so it cannot satisfy the rule that names the App. See [[token#The token of an agent]].
- **The bypass:** the repository admin role is the only bypass actor, with `pull_request` mode, so the maintainer can merge a pull request past a hold without gaining direct pushes to the branch. Approving the head commit still turns the status to `success` without a bypass.
- **`egregore sync`:** with an admin token from `--admin-token-env`, adds the required check and the admin bypass to the first of the repository's own rulesets that applies to the default branch, keeping every other rule and bypass actor. In every ruleset that applies and requires `Review triage` from another source, sync corrects the source. Without a machine config, sync cannot name the App, so it keeps a rule that names one. Run it again after you change `runs` or `identity`. Without such a ruleset it creates `Require review triage` on the default branch. Sync leaves a ruleset that already blocks merges unchanged. `--labels-only` and GitLab skip the rule.
- **`egregore diagnose`:** the `merge-rule` check fails when no ruleset on the default branch requires `Review triage` from the source in the table, when another ruleset requires it from an app that never posts it, or when anyone other than the repository admin role can bypass every ruleset that does. It skips when the forge cannot be read, such as without `--repo` or with a token that cannot see a ruleset's bypass actors.

## See also

- [[Merge queue]]
- [[triage review]]
- [[sync, diagnose, brief, tally]]
- [[Forge and tracker contract]]
