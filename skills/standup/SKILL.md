---
name: standup
description: Write standup notes from common worksites.
disable-model-invocation: true
metadata:
  status: in-trial
---

# Standup
Goal: Write a daily standup in enough detail to be useful, but concise enough to be read in brief.

## Workflow
1. Ensure tools are in-place. A few are required to continue. If they are not present, stop. Required:
   - Obsidian CLI: `obsidian`. You must use the CLI for sync to work. Pass `vault=work-log` to every command; without it, the CLI looks for a vault in the working directory.
   - Google Calendar CLI or MCP
   - GitHub and/or GitLab CLI or MCPs
2. Resolve the user's input. See: "## Input".
3. Run the `~/.agents/skills/standup/evidence.sh <start> <end>` script.
   - `<start>` is the first day in the window, in local time.
   - `<end>` is the day after the window ends, in local time.
4. Inspect the output of the script. It'll give you:
   - each Claude Code session in the window
   - commits authored in each repo those sessions touched
   - other GitLab Activity
   - GitHub issues + PRs
   - things that are open now
5. Use MCPs to collect further data. Skip if a tool is not connected, but note it in the final report.
   - Jira and Confluence
      - Make sure to take review from GitLab activity, not Atlassian!
   - Slack: search for stuff from me in the window. Read-only.
   - Linear
   - meeting transcripts, if available
6. Search the work-log in Obsidian for any other work in the window, including this week's and last week's notes in `Weekly Log/`.
7. Group items into threads of work, such as one ticket, MR, or deliverable. Join sources by ticket key and MR number. One thread can span several sources!
   - Ensure items are _actually_ linked.
8. Sort the threads into three groups before going on. These are working groups, not the note's headings.
   - Yesterday: what moved in the window.
   - Today: threads still open, reviews asked of me, and meetings today that take a real share of the day. Only what a source shows is open or scheduled; never invent a plan.
   - Blockers: my work that waits on someone else, such as an MR whose merge status shows it waiting on a review, or a re-review after I addressed changes. Name who it waits on when the reviewers show it. A draft, or an MR I can merge myself, is not blocked. Read who approved each MR from the script's "approved by" column. An MR with approvers listed and no "more needed" has every approval it requires, so it waits on me to merge, not on them. "N more needed" means it still waits on further approvals, so name who has not approved. "unknown" means the approvals call failed; say so instead of guessing. In the note, a blocked thread goes under Today, or under Priority.
9. Resolve what seems to be a priority. Open issues that are actively being worked on (not those that have sat in review for 2 weeks without action), long agent sessions, big slack threads, or high-priority items from project tracking that have moved are examples of high priority items.
10. Write the note to the weekly log. See "## Weekly log".

## Input
The user will provide a time window, e.g. "yesterday", "last week", "last time I was at work".
Resolve this time window into a real date based on the user's time zone.  If no time window is
given, just use the last working day. Make sure to account for holidays, weekends, time off.
Google Calendar is a mighty asset here to determine what meetings are happening, and what the last work day was (holidays are real and I do take vacation). Note if I have taken vacation btw.

## Template

```
◈◈◈◈◈◈◈◈◈◈
Yesterday:
- <legend marker> ...

Today:
- <legend marker> ...

Priority:
- <legend marker> ...
◈◈◈◈◈◈◈◈◈◈
```

### Legend
- ✅ = done. Something is legitimately finished.
- 🔁 = in review, awaiting approval, or otherwise in a wait loop
- 🛑 = blocked or otherwise paused
- 💭 = any random notes or thoughts

## Weekly log
The `work-log` vault keeps one note per week at `Weekly Log/<YYYY-MM-DD>.md`, named for the week's first work day: Monday, or the first day after it that I'm working.

1. On the week's first work day, create the note from the weekly log template if it doesn't exist yet: `obsidian vault=work-log create path="Weekly Log/<date>.md" template=_template_weekly_log`. The template can't work out last week's date, so end the Start-up line with a link to the newest earlier note in `Weekly Log/` or `Weekly Log/_archive/`.
2. Put the standup directly under today's weekday heading, above the section's `---` rule. `append heading=` adds below that rule, so read the note, insert the standup, and write it back with `obsidian vault=work-log create path="Weekly Log/<date>.md" content=... overwrite`. Don't create daily notes.
3. Read the note back to confirm the standup landed under the right heading.
4. On the day you create the note, end your report with a one-line reminder that I need to fill in its Focus, Energy and Synchronicity. I write those myself: don't ask for them or fill them in.

## Guardrails
- Keep notes concise and skimmable: one line per thread, in whole sentences.
- Prioritize substantial behavior or architecture changes, and the work commits never show: reviews given, causes found, decks and docs written.
- Include cosmetic-only changes (formatting, imports, minor renames), but note them as small.
- Omit sessions that only answered a question.
- Do not infer intent or motivation. Describe changes functionally.
- State only what a source shows. When a thread's outcome is not shown, call it in progress.
- Read only: never post, comment, react, RSVP, or transition anything while gathering.
- Name tickets and MRs by key or number so teammates can follow them.
- A commit's listed branch is the first ref git reached it from, not where it landed. Confirm an MR merged in GitLab before saying so; local remote refs go stale.
- Merging my own MR is shipping it, not a review.
