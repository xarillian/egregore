---
summary: How an implementing agent requests a review of its change (`egregore review request`), how a reviewer reports, and how each finding is answered.
tags: [egregore/commands]
---
# review

Usage:
- `egregore review request <issue> [--repo-path <path>]`
- `egregore review submit <issue> (--file <path> | --no-findings) [--repo-path <path>]`
- `egregore review answer <issue> --finding <id> (--acted-on | --declined "<reason>") [--repo-path <path>]`

Agents run these commands in the [[Adversarial review]] step. Each one goes to the daemon through the socket in `EGREGORE_BOARD_SOCKET`, and the daemon reads the agent's issue and stage from the labels of its terminal. Without the socket, the commands fail.

| Command | Who may run it | Refused when |
|---|---|---|
| `request` | The implementing agent of the issue | The step is off, the worktree has uncommitted changes, the branch has no commit of its own, the issue has a pull request, the reviews have ended, or a finding has no answer |
| `submit` | The reviewer of the issue | The review is no longer open, or the file has no findings, has text before the first one, or is larger than 64 KiB |
| `answer` | The implementing agent of the issue | The ID is unknown, the reason is empty, or the pull request is open |

- **`request`** stores a review of the current commit. During an open review, it names that review and stores nothing.
- **`submit`** reads a Markdown file in which each `##` heading starts a finding. The heading is its title, and the text below says where the problem is and what goes wrong.
- **`answer`** records whether the agent acted on the finding or declined it. A second answer replaces the first until the pull request opens.

Titles and reasons can end up in a pull request. `submit` and `answer` therefore refuse a title or a reason that mentions a login with `@`, or that has a closing keyword before an issue reference, such as `fixes #12`.

## See also

- [[Adversarial review]]
- [[Capabilities and IPC]]
- [[file and open]]
- [[spec submit]]
