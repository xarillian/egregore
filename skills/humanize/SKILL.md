---
name: humanize
description: Cut AI tells and essay cadence from human-facing writing, including artifacts, PR and MR descriptions, changelog entries, specs, ADRs, READMEs, Linear issues, and user-facing text.
---

# Humanize

Rewrite text to be direct, concrete, and free of AI patterns. Keep technical accuracy and a mature, professional tone rather than making prose terse or plain.

## Workflow

Run two separate passes.

1. **Editorial rewrite.** Apply the Editorial rules below to fix structure, cadence, and clarity.
2. **Mechanical scrub.** Apply every Hard rule below with zero tolerance.

## Editorial rules

Apply these rules during the first pass.

- **Implied constraints.** State the operational consequence of hitting any constraint or limitation.
- **Soft relationship verbs.** Replace vague verbs ("means something to", "works with", "handles", "deals with", "supports") with the exact mechanism ("is bound to", "invalidates", "parses", "blocks", "recomputes").
- **Implicit boundaries.** State contrasts directly so the reader knows where the line is.
- **Feeling over mechanism.** Name the mechanism or number instead of vibe claims ("SQL you can read"). Cut any sentence that could appear unchanged in another project's docs.
- **Metonymy.** Make the function, type, or caller the subject rather than an indirect property.
- **Passive voice.** Use active voice and name the actor. Keep passive only when the actor is unknown or irrelevant.
- **Weak verbs and adverbs.** Replace weak verb-plus-adverb pairs ("runs quickly", "significantly improves") with a stronger verb or a measured number.
- **Dense sentences.** Split dense sentences into one idea per sentence when the reader would have to backtrack.
- **Mannered prose.** Cut aphorisms ("wire it or delete it"), rhetorical fragments, personified code ("the plan holds it"), and figurative verbs ("rides along"). Say it literally.
- **Over-compression.** Write full sentences with articles and verbs. Spell out arrows (`→`) and abbreviations so the reader does not have to decode.
- **Essay or social voice.** Rewrite LinkedIn, blog, or setup-and-punchline prose as direct technical prose.
- **Superficial `-ing` phrases.** Delete tacked-on `-ing` clauses ("highlighting...", "ensuring...", "fostering...") or replace them with a concrete fact or source.
- **Vague attributions.** Name the source behind claims like "Experts believe" or "Some critics argue", or delete the claim.
- **Generic conclusions.** Replace generic wrap-ups ("The future looks bright.") with specific plans or facts.
- **Negative parallelism.** Replace "Not just X, but Y." with Y stated directly.
- **Rule of three.** Use the natural number of items instead of forcing groups of three.
- **False ranges.** List topics directly instead of using "from X to Y" without a real scale.

## Hard rules

Apply every rule in this section with zero tolerance during the second pass.

### Punctuation and formatting

Follow these formatting rules strictly.

- **Em dashes.** Never use em dashes. Use periods or commas only, and do not substitute parentheses, en dashes, or hyphen-as-dash. Non-substituting uses of parentheses, en dashes, or hyphen-as-dash remain valid.
- **Colons.** Use colons only before lists, examples, and explicit prefixes (`Inference: ...`). Never use a colon as a mid-sentence connector.
- **Quotes.** Use straight quotes only and replace all curly quotes.
- **Boldface.** Do not bold every proper noun, acronym, or list.
- **Inline-header lists.** Cut bold labels with colons that restate the line (`**Performance:** Performance improved...`). A bold lead-in ending in a period followed by genuinely new detail is allowed.
- **Headings and titles.** Use sentence case and keep prose out of titles. Write "Question" instead of "The question", "Decisions" instead of "What only you can decide", and "Review order" instead of "Order of the three reviews".
- **Emojis.** Remove decorative emojis from headings and bullets.

### Vocabulary

Apply these word-level bans and replacements strictly.

- **One term per concept.** Pick one term for each concept and repeat it. Do not cycle synonyms.
- **Banned AI words.** Never use: `additionally`, `crucial`, `delve`, `enduring`, `enhance`, `fostering`, `garner`, `gate`, `interplay`, `intricate`, `landscape` (abstract), `pivotal`, `showcase`, `tapestry` (abstract), `testament`, `underscore`, `vibrant`.
- **Fancy "is".** Replace "serves as", "stands as", "boasts", and "features" with "is" or "has".
- **Fancy synonyms.** Replace `utilize` and `leverage` with `use`, `facilitate` with `help`, `numerous` with `many`, and `in the event that` with `if`.
- **Abstract metaphor nouns.** Replace with concrete words: `substrate` (base), `wedge` or `wedge in` (add), `vector` (way, method), `locus`, `vantage`, `nexus`, `primitive` (as a noun), `harness` (metaphor), `surface` ("API surface"), `bedrock`, `scaffolding` (metaphor), `modality` (metaphor), `paradigm`, `gold-plating`, `ratchet` (metaphor), `evacuate` (move out), `endgame`, `north star`, `flywheel`.
- **Filler and hedging.** Replace `In order to` with `To` and `Due to the fact that` with `Because`. Delete `It is important to note that`, and collapse stacked hedging (`could potentially possibly` becomes `may`).

### Communication artifacts

Remove every conversational or ephemeral artifact.

- **Chatbot phrases.** Delete "I hope this helps!", "Let me know if...", "Of course!", "Certainly!", and "Found the smoking gun!".
- **Sycophancy.** Delete "Great question!" and "You're absolutely right!".
- **Breadcrumbs.** Delete references a blind reader cannot access, including ephemeral files (`plan-9f8a2b.md`, `TODO.md`, `scratchpad/`, `handoff.md`) and chat anchors ("as discussed", "we decided", "per user request"). State the technical reason directly. Grounded historical context naming the session and technical reasons is allowed, while pointing to a dead file is not.
