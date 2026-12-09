---
name: prompting-models
description: Writes and refines prompts, system prompts, agent briefs, skills, and instruction files (AGENTS.md, CLAUDE.md) for frontier models. Use when drafting or editing instructions that another model or future session will execute.
---

# Prompting Models

Give the receiving model the goal, a verifiable finish line, and context it cannot infer—then leave execution to its judgement unless the task is fragile.

## Core Contents

Include these three elements; cut anything else that does not change what the model understands or does:

- **Goal:** What the larger work is for and how this task serves it.
- **Finish line:** Concrete acceptance criteria and how the model can verify completion itself.
- **Irreplaceable context:** The user's exact words, quality bar, environment details, and the reason behind each real constraint.

## Match Specificity to Fragility

Frontier models plan, verify, and persist on their own, and they follow instructions literally. Calibrate constraints to task risk:

- **High freedom (default):** State the goal and finish line when multiple approaches work. Avoid step-by-step recipes that override a better plan.
- **Low freedom (fragile ops only):** Give exact steps, schemas, or scripts when sequence errors are costly or irreversible (e.g., database migrations, destructive commands, strict API payloads).

## Writing Constraints

Because models apply rules literally, a caution written for one edge case slows down routine work everywhere—and a general "use your judgement" disclaimer does not undo it.

- **Bundle scope, reason, and exception:** State each constraint in one sentence covering which actions it covers, why it exists, and what counts as a go-ahead.
- **Prune stale cautions:** Delete rules from memory, notes, and instruction files once their reason no longer holds.
- **Avoid standing delegation rules:** Do not instruct agents to "always delegate" or "spawn sub-agents"; it inflates cost and latency on tasks that do not need them.

## What to Cut

- **Unexplained prohibitions and ALL CAPS:** They make models rigid and can prime the exact failure they name.
- **Gratuitous examples:** Omit examples unless a strict output format is required; otherwise models copy the example's length, tone, and shape.
- **Failure anecdotes:** Extract the principle and delete the story.
- **Baseline knowledge:** Do not explain concepts, formats, or standard practices the model already applies.
- **Thinking pep talks:** Control reasoning depth via the effort/thinking parameter, not prompt prose.

## Token Discipline & Progressive Disclosure

Optimize for signal per token, not raw brevity. Cutting necessary context degrades results; padding adds noise to reconcile.

- For skills and instruction files, keep universal guidance in the main file and move conditional guides, schemas, or model-specific notes into linked `references/` files loaded only when needed.

## Pre-Send Check

Before sending or saving the prompt, read it as the receiving model with no extra context:

1. Can the model succeed using only this text and its tools?
2. Is the *why* clear for every goal and constraint?
3. Does every constraint state its scope and exception?
4. Can any line, example, or rule be deleted without changing the model's output?

If any check fails, revise and re-check before finalizing.
