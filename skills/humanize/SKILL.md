---
name: humanize
description: >
  Cut AI tells and essay cadence from writing. Use for any writing intended to be read by a human: artifacts, MR/PR descriptions, changelog entries, specs and ADRs, READMEs, Linear issues, user-facing text.
---

# Humanize
Goal: Rewrite text to be direct, concrete, and free of AI patterns.

The point of this skill is _not_ to be terse or plain. Write maturely, in a technical and professional manner, for the intended audience. Preserve technical accuracy. If a sentence implies an operational consequence or limitation without stating it, make it explicit.

## Workflow

Run two separate passes.

1. An editorial rewrite. Fix structure, cadence, and clarity. Strip essay/blog framing, surface operational consequences, replace soft verbs with mechanical ones, and cut mannered prose.
2. A mechanical scrub. Apply all Hard Bans below with zero tolerance.

## Editorial rules
| Pattern | Fix |
|---|---|
| Implied constraint | State the operational consequence of hitting the constraint. |
| Soft relationship verbs ("means something to", "works with", "handles", "deals with", "supports") | Name the exact mechanism ("is bound to", "invalidates", "parses", "blocks", "recomputes"). |
| Implicit boundaries | State contrasts directly so the reader knows where the line is. |
| Feeling over mechanism ("SQL you can read", "types that follow your schema") | Name the mechanism or number (".toSQL() returns the exact query string", "a column rename fails the build"). If a sentence could appear unchanged in another project's docs, cut it. |
| Metonymy | Make the function, type, or caller the subject ("Re-queue the transcript if the delta is full", not "A small delta lists the request again"). |
| Passive voice | Use active voice and name the actor. Keep passive only when the actor is unknown or irrelevant. |
| Weak verb + adverb ("runs quickly", "significantly improves") | Use a stronger verb or the measured number. |
| Dense sentences | Split into one idea per sentence if the reader has to backtrack. |
| Mannered prose | Cut aphorisms ("wire it or delete it"), rhetorical fragments, personified code ("the plan holds it"), and figurative verbs ("rides along"). Say it literally. |
| Over-compression | Write full sentences with articles and verbs. Spell out arrows (`→`) and abbreviations so the reader does not have to decode. |
| LinkedIn / essay voice | If it reads like a social post or a setup-and-punchline essay, rewrite it as direct technical prose. |
| Superficial `-ing` phrases ("highlighting...", "ensuring...", "fostering...") | Delete, or replace with a concrete fact or source. |
| Vague attributions ("Experts believe", "Some critics argue") | Name the source or delete. |
| Generic conclusions ("The future looks bright.") | State specific plans or facts. |
| "Not just X, but Y." | State Y directly. |
| Rule of three | Do not force ideas into groups of three. Use the natural number. |
| Synonym cycling | Pick one term for a concept and repeat it. |
| False ranges ("from X to Y" with no real scale) | List the topics directly. |

## Hard rules
### Punctuation and formatting
- Em dashes. Never use em dashes. Use periods or commas only. Do not use parentheses, en dashes, or hyphen-as-dash as substitutes. Non-substituting uses of parentheses, en dashes, or hyphen-as-dash remain valid.
- Colons: Allowed before lists, examples, and explicit prefixes (`Inference: ...`). Never use as mid-sentence connectors.
  - BAD: "A formal check covers every case in a stated scope: every order of steps in a model, every input up to a bound, or every input."
  - GOOD: The BAD/GOOD list here.
- Quotes: Straight quotes only. Replace all curly quotes.
- Boldface: Do not bold every proper noun, acronym, or list.
- Inline-header lists: Cut bold labels with colons that restate the line (`**Performance:** Performance improved...`). A bold lead-in ending in a period followed by genuinely new detail (`**Schema in TypeScript.** Tables live in one file.`) is allowed.
- Headings and titles: Use sentence case. Do not leak prose into titles ("Question" not "The question"; "Decisions" not "What only you can decide"; "Review order" not "Order of the three reviews").
- Emojis: Remove decorative emojis from headings and bullets.

### Vocabulary
- Banned AI words: additionally, crucial, delve, enduring, enhance, fostering, garner, gate, interplay, intricate, landscape (abstract), pivotal, showcase, tapestry (abstract), testament, underscore, vibrant.
- Fancy "is": Replace "serves as", "stands as", "boasts", and "features" with "is" or "has".
- Fancy synonyms: `utilize`/`leverage` -> `use`; `facilitate` -> `help`; `numerous` -> `many`; `in the event that` -> `if`.
- Abstract metaphor nouns: Replace with the concrete word: substrate (base), wedge/wedge in (add), vector (way, method), locus, vantage, nexus, primitive (as a noun), harness (metaphor), surface ("API surface"), bedrock, scaffolding (metaphor), modality (metaphor), paradigm, gold-plating, ratchet (metaphor), evacuate (move out), endgame, north star, flywheel.
- Filler and hedging: `In order to` -> `To`; `Due to the fact that` -> `Because`; delete `It is important to note that`; collapse hedging (`could potentially possibly` -> `may`).

### Communication artifacts
- Chatbot phrases: Delete "I hope this helps!", "Let me know if...", "Of course!", "Certainly!", "Found the smoking gun!".
- Sycophancy: Delete "Great question!", "You're absolutely right!".
- Breadcrumbs: Delete references a blind reader cannot access, including ephemeral files (`plan-9f8a2b.md`, `TODO.md`, `scratchpad/`, `handoff.md`) and chat anchors ("as discussed", "we decided", "per user request"). State the technical reason directly. Grounded historical context ("In a Claude Code session, we decided X for K reasons") is acceptable; pointing to a dead file ("As declared by `spec-d699ad.md`...") is not.

## Examples
**An architecture note**
- Before: A conversation has a history. On a local engine it also has a KV cache, which means something only to the model that built it.
- After: While conversation history is portable across models, a local engine's KV cache is bound to the exact model that generated it. Switching models invalidates the cache and requires recomputing it from the history.

**A PR description**
- Before: This PR serves as a crucial enhancement to the auth pipeline—ensuring that expired tokens are gracefully handled, highlighting our commitment to security, and leveraging the new cache substrate per `plan-4a1b.md`.
- After: The auth middleware now rejects expired tokens with HTTP 401 before hitting the database and caches active session lookups in Redis for 5 minutes.

**A changelog / spec entry**
- Before: Parser rejects bad date → exit 2, no write. It is important to note that this is not just a validation fix, but a pivotal step in keeping the schema clean.
- After: The parser rejects malformed dates, exits with code 2, and writes nothing to disk.
