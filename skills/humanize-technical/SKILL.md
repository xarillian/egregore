---
name: humanize-technical
description: Layered technical-writing standard combining Diátaxis structure, Google developer style, Simplified Technical English (STE), and Global English. Use when writing or reviewing docs, RFCs, READMEs, PR descriptions, logs, or commit messages.
---

# Humanize technical

Write technical documentation that a tired engineer understands on the first read. Apply `humanize` to every document this skill touches. Mix sentence lengths instead of flattening prose into robotic fragments, and keep a long sentence when it carries one thought. When a rule makes a sentence worse, rewrite the sentence another way or break the rule.

## Workflow

Run three separate passes.

1. **Mode and structure.** Assign one Diátaxis mode (skip for PR descriptions and commit messages), split mixed-mode content into linked documents, and fix heading hierarchy and lists.
2. **Clarity and syntax.** Apply the Editorial rules below and in `humanize`.
3. **Mechanical scrub.** Apply every Hard rule below and in `humanize` with zero tolerance.

## Diátaxis modes

Give each document one mode, and never mix modes on the same page.

- **Tutorial.** Learning by doing. State what the learner will build, make every step produce a visible result, and state what they should see. Limit explanation to one clause and a link.
- **How-to.** Steps to a goal. Solve one problem, assume competence, write actions only with forks allowed, and name the guide after the task.
- **Reference.** Facts for lookup. Describe only, stay dry, complete, and certain, and mirror the structure of the thing described.
- **Explanation.** Understanding and why. Cover one bounded topic with context, including design decisions, history, constraints, and alternatives. Opinion is allowed here and nowhere else.

## Editorial rules

Apply the Editorial rules in `humanize` first, including active voice outside procedures, full sentences with articles and verbs, splitting dense sentences, naming mechanisms over feelings, and cutting superficial `-ing` phrases. Then apply these technical rules.

- **Vague references.** Name the exact symbol, file, flag, command, or failure instead of abstract references.
- **Jargon and patterns.** Use the words a developer says out loud, and define named patterns on first use.
- **Conditions and warnings.** Put a condition or warning before the instruction it guards, and put the common case first.
- **Procedures.** Write direct commands in the present tense, addressing the reader as "you", instead of narrated or passive steps.
- **Sentence length.** Keep one instruction per sentence, targeting under 20 words, and one thought per sentence elsewhere, targeting under 25 words.
- **Modifiers.** Place "only" and "not" directly next to the word they modify.
- **Long noun strings.** Break long noun strings up with prepositions.
- **Pronouns.** Point every pronoun, such as "it", "they", "this", or "which", at one obvious noun. Never use "this" or "which" to refer to an entire preceding clause.
- **Structural "that".** Keep "that" when dropping it invites a misread.
- **Lists and groupings.** Repeat the article in a series when it prevents a misread, and make clear which items "and" or "or" joins.
- **Openings and pre-announcements.** Do not start consecutive sentences with the same phrase, and do not announce what you are about to say.
- **Link text.** State where a link goes instead of "click here" or "this doc".
- **Gerunds and participles.** Replace unnecessary gerunds and participles with direct verbs where possible.

## Hard rules

Apply every Hard rule in `humanize` first, then apply these technical rules with zero tolerance.

### Punctuation and formatting

Follow these formatting rules strictly.

- **Semicolons.** Never use semicolons. Use periods for clause breaks (em dashes are banned in `humanize`).
- **No slashes or `(s)`.** Write "or" instead of `/` except in file paths and URLs, and write the plural or singular form instead of `file(s)`.
- **Parentheses.** Text inside parentheses must be a complete grammatical unit.
- **Serial commas.** Always use the Oxford comma.
- **Headings.** Make each heading carry the point, use one `h1` per page, and never skip heading levels (sentence case and titles are in `humanize`).
- **Lists.** Use numbered lists for sequences and bullets for everything else. Introduce every list with a complete sentence, and keep all items grammatically parallel.
- **Inline styling.** Format code, symbols, flags, and paths in code font. Format UI elements in **bold**.

### Vocabulary and phrasing

Apply these vocabulary rules strictly.

- **One meaning, one verb.** Give each word one meaning and use one verb per action (one term per concept is in `humanize`).
- **Banned procedure words.** Never use "please", "simply", "easy", or "quickly" in instructions.
- **Banned expressions.** Cut idioms, colloquialisms, metaphors (abstract metaphor nouns are listed in `humanize`), and Latin abbreviations, such as `e.g.`, `i.e.`, and `etc.`. Write "for example" or "that is", and drop `etc.`.

## Artifact and repo specifics

Apply these repository and document rules to every document this skill touches.

- **Product UI strings.** Do not use this skill for product UI strings. Follow your product copy guidelines for those.
- **PR descriptions and commit messages.** Apply every rule except Diátaxis. Write PR bodies as briefings that a reviewer can read in under a minute.
- **Code snippets.** Indent with tabs and use real file paths.
- **Counts and directory trees.** Verify that every count or tree claim is true at the commit that lands it, and include the exact command that regenerates it.
