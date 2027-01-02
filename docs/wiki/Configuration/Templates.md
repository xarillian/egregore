---
summary: The templates a person can edit (pull request, snag issue, comment signature, a project's issue templates), where each is read from, and the placeholders in them, a person's own included.
tags: [egregore/configuration]
---
# Templates

Three texts that egregore uses are files that a person can edit, for a project or for a machine.

| Template | Project file | Machine file |
|---|---|---|
| `pull-request` | Where the project's forge reads it (see [[#Pull request template]]) | `~/.config/egregore/templates/pull-request.md` |
| `snag` | `.agents/templates/snag.md` | `~/.config/egregore/templates/snag.md` |
| `comment-signature` | `.agents/templates/comment-signature.md` | `~/.config/egregore/templates/comment-signature.md` |

egregore uses the first file it finds, whole: the project's, then the machine's, then the one that it ships. A file that exists and cannot be read, such as a dangling symlink, is an error that names its path. So is a project's file that links out of its checkout, or to a file there that git does not track, because a merged branch could point it at a secret of the machine, such as an ignored `.env`. egregore never goes on to the next place, because the person would not learn that it ignores their template.

The [[Desktop window#The Config page|Config page of the window]] edits the templates of the machine and of each project. In a terminal, to start from the text in use, print it to another file and move that into place:

```sh
egregore template show snag > /tmp/snag.md && mv /tmp/snag.md .agents/templates/snag.md
```

Do not redirect into the template's own path. The shell empties that file first, so `egregore` would read an empty template and print nothing.

`egregore template show <name> [--repo-path <path>]` prints only the template to stdout, and where it came from to stderr. `egregore diagnose` reports the source of each template, and warns about a placeholder that nothing fills in, and about an empty `pull-request` or `snag` template.

## Which checkout

The pull request template comes from the checkout that the command works on, so a branch that changes it is checked against its own copy. The snag template and the comment signature come from the main checkout, because `.agents/` can be untracked, and because a branch that is not merged must not put text into another agent's prompt. A merged change to the signature does reach every agent's prompt. To hold such a change for the maintainer, list `.agents/templates/` in `.agents/protected`.

## Placeholders

egregore replaces `{{name}}` with a value. It leaves a name that it does not know as written. A replaced value is never read for placeholders.

egregore fills in these:

| Template | Placeholder | Value |
|---|---|---|
| `snag` | `{{summary}}` | What the reporting agent observed |
| `snag` | `{{hypothesis}}` | The suspected cause, marked as not verified |
| `snag` | `{{kind}}` | `repair` or `improvement` |
| `snag` | `{{repo}}` | The project that the snag is about |
| `snag` | `{{model}}` | The model of the reporting agent |
| `snag` | `{{occurrences}}` | How many times the ledger recorded the snag |
| `snag` | `{{fingerprint}}` | The ID that the ledger groups repeats of the snag by |
| `comment-signature` | `{{model}}` | The model of the agent that comments |
| `comment-signature` | `{{work}}` | What the agent works on, such as `issue-12` or `pr-47` |

It fills in none of `pull-request`, because an agent or a person writes the description.

### Your own placeholders

A person can add placeholders with a fixed text. They work in all three templates.

| Place | File |
|---|---|
| Project | `.agents/templates/placeholders.ftl` |
| Machine | `~/.config/egregore/templates/placeholders.ftl` |

Each file is in the [Fluent](https://projectfluent.org/fluent/guide/) format:

```ftl
# Who answers for the project
team = Platform
contact = Ask the { team } desk.
```

With that file, a template that says `{{team}}` reads "Platform". egregore reads both files, and a project's placeholder wins over the machine's with the same name. The project's file comes from the main checkout, as the snag template does.

These limits apply:

- A name starts with a letter and has only letters, digits, `-`, and `_`. A name that egregore fills in, in a template or in one of its prompts, is refused.
- A text cannot hold `{{`. To use one placeholder in another, write `{ name }`. Both must be in the same file.
- A file that egregore cannot use is an error for every template, as an unreadable template is.
- GitHub, GitLab, and Forgejo do not fill in placeholders. A person who opens a pull request on the forge's own page sees `{{team}}` in the template.

The Placeholders page of the [[Desktop window#The Config page|Config page]] adds, changes, and deletes them. `egregore template show` prints a template with them filled in, so a file that starts from its output holds their texts and not their names.

egregore describes its own placeholders in the same format, in `crates/config/locales/en-US/placeholders.ftl`.

## Pull request template

| Forge | Directories, in order | File name |
|---|---|---|
| GitHub | `.github/`, the root, `docs/` | `pull_request_template` in any letter case, with `.md`, `.txt`, or no extension |
| GitLab | `.gitlab/merge_request_templates/` | `Default.md` in any letter case |
| Forgejo | the root, `.forgejo/`, `.gitea/`, `.github/`, `docs/` | `PULL_REQUEST_TEMPLATE.md`, then `pull_request_template.md` |

`egregore pr open` and the `preflight` [[hook]] refuse a description that lacks a heading of the template. They compare names without regard to letter case or level, and ignore headings in code blocks and HTML comments. The `humanize` rules do not apply to a heading that the template has. Every heading is required, so leave an optional one out of the template.

These limits apply:

- Only `#` headings count. A template that underlines its headings with `===` or `---` requires none.
- GitHub documents no order among its three directories. The order above is egregore's.
- GitHub uses a file in a `PULL_REQUEST_TEMPLATE/` directory only when a URL names it, so egregore does not read that directory.
- GitLab prefers a template from the project's settings, and then one from the parent group, over the repository's file. egregore reads only the file.
- Forgejo also accepts YAML forms. egregore skips them, because they have no Markdown headings.

## Issue templates

A project can have any number of issue templates, which its forge offers for a new issue. The Templates page of a project lists them after the three templates above, adds one with **+**, and removes the selected one with **Delete template**. Both wait for **Save**, as every edit does. Global has none, because a forge reads them from a repository.

| Forge | Folders |
|---|---|
| GitHub | `.github/ISSUE_TEMPLATE/` |
| GitLab | `.gitlab/issue_templates/` |
| Forgejo | `.forgejo/ISSUE_TEMPLATE/`, `.gitea/ISSUE_TEMPLATE/`, `.github/ISSUE_TEMPLATE/`, `.gitlab/ISSUE_TEMPLATE/`, `ISSUE_TEMPLATE/`, `docs/ISSUE_TEMPLATE/` |

A new template goes in the folder of the first one that exists, or else in the first folder of the table. On GitHub and Forgejo it starts with a `name` and an `about` in its front matter, because those forges do not offer a template without them. GitLab names a template after its file.

These limits apply:

- The page lists only `.md` files. It skips YAML issue forms and `config.yml`.
- egregore fills in no placeholder in an issue template, and `egregore template show` does not print one. Agents read the file itself.
- Forgejo also reads the folders above in lowercase, as `issue_template/`. The page does not.

## Comment signature

An agent ends each comment on the forge with the filled-in signature, a blank line, and the hidden `egregore:agent` tag that [[Comment hand-over]] reads. The tag is not part of the template, and egregore always adds it.

The tag stands alone in these cases:

- The template is empty, which turns the visible signature off.
- egregore does not know the model, as when a person runs `egregore spec submit --blocked`.
- The [[Stall watch]] writes the comment, because no model does.

Do not type an `egregore:agent` tag into the template. The agent that it names would skip every signed comment. `egregore diagnose` warns about it.

## Sandbox

A [[Servitor sandbox|sandbox]] mounts the machine's templates directory read-only, with the targets of the symlinks in it. An edit reaches a running agent. The daemon lists the symlink targets when it starts, so restart it after you replace a template with a symlink. If the templates directory is itself a symlink, use absolute paths for the links in it. A templates directory created after an agent starts reaches the next agent.

## See also

- [[Project manifest]]
- [[Machine config]]
- [[Comment hand-over]]
- [[Self-repair loops]]
- [[file and open]]
