---
summary: The [pickup] manifest section that says which unclaimed issues the daemon may list, and how each tracker receives it.
tags: [egregore/configuration]
---
# Pickup filter

The `[pickup]` section of `.agents/egregore.toml` says which unclaimed issues the daemon may list. The operator can [[Issue control|add or remove a single issue]] in spite of it. The daemon acts only on listed issues: the stage guard, issue triage, claims and dispatch never see an issue the filter leaves out, so the filter is the one place to narrow what the daemon takes as a rule.

```toml
[pickup]
assignee = ["@daemon", "@maintainer", "@none"] # any of these; the default
labels = ["agent"]                         # every one of these
exclude_labels = ["blocked"]               # none of these
status = ["Todo"]                          # any of these GitHub statuses or Linear workflow states
project = "Factory"                        # a Linear project name, or a GitHub Projects board as OWNER/NUMBER
priority = ["p0", "p1"]                    # any of these
creator = "alice"                          # the user who opened the issue
raw = 'milestone:"v2"'                     # a filter in the tracker's own language
# unfiltered = true                        # take every issue the tracker lists, apart from assignee
```

Every key is optional, but the section must set at least one. An issue must pass every setting, and `raw` as well.

## Keys

- `assignee` lists who may hold the issue. `"@daemon"` is the account the daemon logs in to the tracker as, `"@maintainer"` is the maintainer (`[tracker] maintainer`, which the daemon requires), and `"@none"` is nobody. Any other entry names a user: a login on GitHub and GitLab, or an email, name or display name on Linear. Without the key the daemon takes issues assigned to `@daemon`, `@maintainer` or nobody, so it never picks up an issue someone else holds unless `assignee` names them.
- `labels` and `exclude_labels` require every listed label, and forbid each excluded one.
- `status` narrows pickup within the stages the daemon already lists: the GitHub status, or the Linear workflow state. It does not change which status stands for which stage.
- `project` names a Linear project or a GitHub Projects board. On Linear, issues egregore issue creates, such as snags with `target = "tracker"`, join the same project.
- `priority` takes names from the project's [[Labels#Priorities|list of priorities]], which is `p0` to `p3` by default. On Linear, it takes `Urgent`, `High`, `Medium`, and `Low`.
- `creator` names the user who opened the issue.
- `raw` is GitHub search qualifiers, GitLab query parameters (`key=value&key=value`), or a Linear `IssueFilter` as a JSON object.
- `unfiltered = true` says the project takes every issue the tracker lists. Only `assignee` may stand beside it.

The manifest refuses `status` and `project` on GitLab and Forgejo: their REST issues APIs cannot filter on status, and each tracker is already one project. Use `labels` or `raw` there, for example `milestone=v2` on GitLab and `milestones=v2` on Forgejo. A GitHub `raw` may not use `repo:`, `org:`, `user:` or `is:`, which would widen or contradict the listing. A GitLab `raw` may not set a parameter the adapter sets itself (`state`, `labels`, `not[labels]`, `scope`, `assignee_id`, `assignee_username`, `author_username`, `page`, `per_page`).

## Edit the filter in the window

The **Filter** button on the [[Desktop window#Home page|Home page]] opens a panel that edits every key of the section, one project at a time. The panel reads and writes the manifest itself, so it works without a daemon. That matters because the daemon does not start while a project has no filter. When the last key goes, the panel removes the section, since an empty one is refused.

With a daemon, the panel shows how many open issues match the filter, before it is saved too. It differs from the counts of [[status]]:

- It counts open issues at every stage, those that an agent works on included. `egregore status` counts the issues that the daemon lists.
- `status` in the filter counts. The check for a [[#Pull requests that need a repair|repair]] leaves it out.
- On GitHub it comes from the search, so it stops at 1,000 for each assignee and status, and an issue that changed moments ago can be missing.

The total beside it is every open issue of the project, whatever the filter says.

## A project without the section

`egregore daemon run` refuses to start while any project it would poll has no `[pickup]` section, since one missing section stops the daemon for every project. The error lists every such project with its manifest path. A bare `egregore` (`start`) checks first and exits with the same error before it launches the aeon or the daemon, so the refusal appears in the maintainer's terminal rather than in a daemon tab that closed. `egregore diagnose` fails its `pickup` check the same way. Other commands, such as `status` and `triage issue`, still run and list by the default assignees. A running daemon reads `[pickup]` again before each pass, and it keeps the last valid filter while the manifest is invalid. See [[run#Manifest changes]].

## Claimed issues stay listed

Each tracker lists claimed issues (In progress and In review on GitHub, `egregore:in-progress` on GitLab, the claimed state on Linear) without the filter, and unclaimed issues with it. Work in flight stays in view when its assignee or labels change.

The claimed stage does not show who claimed an issue, because a person can move an issue there. [[status]] therefore asks the tracker which of the claimed issues that egregore did not dispatch pass the filter, and leaves out the others.

## Issues that the operator added or removed

The queue is what the filter matches and what the operator adds by hand. An added issue stays listed after a restart and after a change of the filter, until it closes or the operator removes it. A removed issue stays out while it is unclaimed, although the filter matches it. Neither one changes the manifest. See [[Issue control]].

Each pass reads the added issues that the filtered listing leaves out from the tracker, by their numbers.

## Pull requests that need a repair

[[CI repair]] and conflict hand-over repair only pull requests in the filter. When an open pull request is red or conflicts and does not carry its issue's fingerprint, each pass asks the tracker whether the issue passes the filter. `egregore status` asks too. The question covers issues at any stage, so `status` does not count. Every other key and `raw` do. With no such pull request, the daemon does not call the tracker.

The default filter takes unassigned issues, so it also takes the pull requests people open for them. Set `labels` or `assignee` to keep agents off those branches.

## What each tracker receives

On GitHub, GitLab, and Linear the filter goes to the tracker, and the daemon never fetches every issue to filter it locally. On Forgejo only `raw` goes into the issues query, and the adapter checks the other settings on each issue the query returns.

| Setting | GitHub search | GitLab issues query | Linear `IssueFilter` |
|---|---|---|---|
| `assignee` | one search per entry: `assignee:<login>` or `no:assignee` | one query per entry: `scope=assigned_to_me`, `assignee_id=None` or `assignee_username=<user>` | `or` of `isMe`, `null`, or a match on email, name or display name |
| `labels` | `label:<name>` for each | added to `labels=`, which requires every label | `labels.some.name.eq` for each |
| `exclude_labels` | `-label:<name>` for each | `not[labels]` | `labels.every.name.nin` |
| `status` | `status:<name>` in place of `status:Todo`, one search per status | refused | `state.name.in` |
| `project` | `project:OWNER/NUMBER` | refused | `project.id.eq`, looked up by name |
| `priority` | `label:p0,p1` (any of) | one query per priority, adding its label to `labels=` | `priority.in`, `Urgent` as 1 through `Low` as 4 |
| `creator` | `author:<login>` | `author_username` | a match on `creator` |
| `raw` | appended last | appended last | joined with `and` |

GitHub resolves `@daemon` to a login once per adapter, through the forge's authenticated actor, since search may not resolve its own `@me` under an App installation token. With `[github_app]`, the daemon's account is the App's bot. No issue can be assigned to a bot, so `@daemon` drops out of the search and the rest of the list still applies: the default takes the maintainer's issues and unassigned ones.

On Linear, a triage pass assigns an unassigned issue to the credentials' user only when the manifest sets `assignee` itself and lists both `"@daemon"` and `"@none"`. Under the default nobody is assigned.

To check issues for a repair, the GitLab query names them with `iids[]`, and the Linear filter with `number.in`. GitHub search has no qualifier for an issue number, so the daemon reads the pages of one search per assignee until it has found every issue it asks about. GitHub search returns at most 1,000 results, and an issue that changed moments ago can be missing from them until a later pass. An issue past the first 1,000 results counts as outside the filter, so its pull request gets no repair.

Each listing call returns at most 100 issues. GitHub makes one search for claimed issues and one for each assignee and status pair. GitLab makes one call for each unclaimed stage label, assignee and priority, plus one for the claimed label.

## See also

- [[Project manifest]]
- [[Daemon reconcilers]]
- [[Forge and tracker contract]]
- [[run]]
- [[status]]
