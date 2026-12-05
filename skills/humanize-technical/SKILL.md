---
name: humanize-technical
description: >
  Layered technical-writing standard combining Diátaxis structure, Google developer style, Simplified Technical English (STE), and Global English. Use when writing or reviewing docs, RFCs, READMEs, PR descriptions, logs, or commit messages.
---

# Humanize technical

Goal: Write technical documentation that a tired engineer understands on the first read.

The point of this skill is _not_ to flatten every sentence into robotic fragments. Mix sentence lengths: split sentences that carry two thoughts, and keep a long sentence when it carries one. When a rule makes a sentence worse, rewrite the sentence another way or break the rule.

## Workflow

Run three separate passes.

1. **Mode and structure.** Assign one Diátaxis mode (skip for PRs and commit messages). Split mixed-mode content and link to it instead. Fix heading hierarchy and list structure.
2. **Clarity and syntax.** Rewrite sentences for directness, single-reading grammar, and STE instruction discipline using the Editorial rules table.
3. **Mechanical scrub.** Apply all Hard rules below with zero tolerance, then run the `humanize` skill to strip AI vocabulary, filler, hedging, and formatting tells.

## Mode selection (Diátaxis)

One document, one mode. Do not mix modes in the same page.

| Mode | Purpose | Rules |
|---|---|---|
| **Tutorial** | Learning by doing | State what the learner will build. Every step produces a visible result, and you state what they should see. Limit explanation to one clause and a link. |
| **How-to** | Steps to a goal | Solve one problem. Assume competence. Write actions only; allow forks. Name the guide after the task. |
| **Reference** | Facts for lookup | Describe only. Stay dry, complete, and certain. Mirror the structure of the thing described. |
| **Explanation** | Understanding and why | Cover one bounded topic. Give context: design decisions, history, constraints, and alternatives. Opinion is allowed here and nowhere else. |

## Editorial rules

| Pattern | Fix |
|---|---|
| Abstract or vague references ("schema changes can cause issues") | Name the exact symbol, file, flag, command, or failure ("a column rename fails the build"). |
| Invented jargon or undefined patterns | Use the words a developer says out loud. Define named patterns on first use. |
| Condition or warning after the action | Put the condition or warning before the instruction it guards, and put the common case first. |
| Narrated or passive procedures ("The config is then updated by running...") | Write direct commands in the present tense, addressing the reader as "you" ("Run `sync-config` to update the config."). |
| Passive voice outside procedures | Name the actor. Keep passive only when the actor is unknown or irrelevant. |
| Overloaded sentences | Keep one instruction per sentence (target under 20 words) and one thought per sentence elsewhere (target under 25 words). |
| Misplaced modifiers ("only", "not") | Place the modifier directly next to the word it changes. |
| Long noun strings ("database connection pool timeout threshold value") | Break them up with prepositions ("the timeout threshold for the database connection pool"). |
| Ambiguous pronouns ("it", "they", "this", "which") | Point every pronoun at one obvious noun. Never use "this" or "which" to refer to an entire preceding clause. |
| Dropped structural words ("Ensure the server starts") | Keep "that", articles ("the", "a"), and verbs so the sentence parses on the first pass ("Ensure that the server starts"). |
| Ambiguous lists or groupings | Repeat the article in a series when it prevents a misread. Make clear which items "and" or "or" joins. |
| Repetitive sentence openings or pre-announcements | Do not start consecutive sentences with the same phrase, and do not announce what you are about to say. |
| Weak link text ("click here", "this doc") | Use link text that states where the link goes ("the authentication reference"). |
| Unnecessary `-ing` forms | Replace gerunds and participles with direct verbs where possible. |

## Hard rules

### Punctuation and formatting
- **Periods only for clause breaks:** Never use semicolons or em dashes.
- **No slashes or `(s)`:** Write "or" instead of `/` (except in file paths and URLs), and write the plural or singular form instead of `file(s)`.
- **Parentheses:** Text inside parentheses must be a complete grammatical unit.
- **Serial commas:** Always use the Oxford comma.
- **Headings:** Use sentence case and make each heading carry the point. Use one `h1` per page and never skip heading levels.
- **Lists:** Use numbered lists for sequences and bullets for everything else. Introduce every list with a complete sentence, and keep all items grammatically parallel.
- **Inline styling:** Format code, symbols, flags, and paths in code font. Format UI elements in **bold**.

### Vocabulary and phrasing
- **One name, one meaning:** Call each concept by one name everywhere, give each word one meaning, and use one verb per action.
- **Banned procedure words:** Never use "please", "simply", "easy", or "quickly" in instructions.
- **Banned expressions:** Cut idioms, colloquialisms, metaphors, and Latin abbreviations (`e.g.`, `i.e.`, `etc.`). Write "for example" or "that is", and drop `etc.`.

## Artifact and repo specifics

- **Scope:** Apply `humanize` to every document this skill touches. Do not use this skill for product UI strings; follow your product copy guidelines for those.
- **PR descriptions and commit messages:** Apply every rule except Diátaxis. Write PR bodies as briefings that a reviewer can read in under a minute.
- **Code snippets:** Indent with tabs. Use real file paths.
- **Counts and directory trees:** Verify that every count or tree claim is true at the commit that lands it, and include the exact command that regenerates it.

## Examples

**A procedure (How-to)**
- Before: Simply click on Settings/Preferences and update the file(s) so that the cache is cleared; this will quickly fix the stale state, etc.
- After: If the dashboard shows stale data, clear the local cache.
  1. Open **Settings**.
  2. Select **Clear cache**.
  3. Reload the page to confirm that the current data appears.

**A reference note**
- Before: The config parser handles timeout value threshold overrides which can cause issues if they aren't set properly (e.g. negative numbers).
- After: The `parseConfig` function reads `timeout_ms` from `config.toml`. If `timeout_ms` is less than 1, the process exits with code 2.

**A PR description**
- Before: This PR updates the worker pool—ensuring that jobs are retried properly, which was causing failures in prod. Please see the updated tree below.
- After: The worker pool now retries transient HTTP 503 responses up to 3 times with exponential backoff before moving jobs to `dead_letter`. Before this change, a single 503 dropped the job without logging.
