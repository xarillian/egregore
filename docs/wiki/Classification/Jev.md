---
summary: What Jev is, how Egregore calls it, and where TypeSafe's documentation and best-use guidance live.
tags: [egregore/classification]
---
# Jev

Jev is TypeSafe's flagship model and the first of its **System One** models. Egregore's default [[Glossary#Decision model|decision model]] is Jev. It reads a *state* (here, a diff, an issue, or a pull request) together with typed *questions* and returns structured answers with probabilities. It does not generate text.

## How Egregore uses it

- **Backend:** `[classifier] backend = "jev"` in the [[Project manifest]], which is also the default. The adapter posts to `https://api.typesafe.ai/v1/systemone`.
- **Model:** `[classifier] model` names the Jev release, such as `jev-1.14.0`.
- **Credentials:** `TYPESAFE_API_KEY`. In CI it comes from the repository's `Triage` environment, named by `[triage] environment`. On a machine, Egregore reads it as [[Secrets]] describes. The daemon never passes it to agents, and agent terminals unset it, so Jev runs by hand are the maintainer's to start. When the daemon triages a project with Jev and the key is missing, it warns at startup.
- **Questions:** each [[Glossary#Classifier|classifier]] and [[Decision-model lints|lint]] becomes a Choice question. Its `instructions` and `criteria` come from the YAML file, and its answer's probabilities feed the [[Glossary#Floor|floor]].
- **The name is reserved:** `jev` always means Jev, so no local model may take it. A project that sets `backend = "local"` never reaches Jev. See [[Local decision models]].
- **Where it runs:** [[triage issue]] on the daemon's machine for GitHub issues, [[triage review]] and `egregore triage lints` in CI, `egregore lint` and preflight on a machine, and the `--decision-model` flag.

## Documentation

TypeSafe publishes its documentation at <https://docs.typesafe.ai>. The index for agents is <https://docs.typesafe.ai/llms.txt>, and every page is available as Markdown by adding `.md` to its URL. Pages that matter most here:

| Page | Read it for |
|---|---|
| [Introduction](https://docs.typesafe.ai/introduction.md) | What Jev returns and why it is not a text generator |
| [System One](https://docs.typesafe.ai/concepts/system-one.md) | How a System One model differs from an LLM |
| [State](https://docs.typesafe.ai/concepts/state.md) | How to shape the content a question judges |
| [Primitives](https://docs.typesafe.ai/primitives.md), [Choice](https://docs.typesafe.ai/primitives/choice.md), [Noul](https://docs.typesafe.ai/primitives/noul.md) | The question types and how to choose between them |
| [How to build with TypeSafe](https://docs.typesafe.ai/concepts/how-to-build-with-system-one.md) | The design guide: code keeps control, Jev makes narrow judgments |
| [Model jaggedness](https://docs.typesafe.ai/model-jaggedness.md) | Known failure modes and what to do instead |
| [Confidence](https://docs.typesafe.ai/confidence.md) | How probability and confidence differ, and how to act on them |

## Best use, as TypeSafe states it

These points come from the pages above. Read the pages before relying on this summary.

- **Code keeps control.** Keep deterministic work and side effects in code, and insert Jev only where a judgment is needed. Do not ask the model for something code can compute exactly, such as counting or arithmetic.
- **Ask narrow questions.** Each question should be one well-scoped judgment a knowledgeable person could make in seconds. Split a broad or combined judgment into several questions and combine the answers in code.
- **Write literal criteria.** Jev answers the question as written. State the exact condition and put boundary cases in the criteria.
- **Give each question only what it needs.** Accuracy falls as the state fills with content unrelated to the decision, so filter first.
- **Mind option order.** Jev leans toward the option that comes first. Reorder the options and check that the answer stays consistent.
- **Beware adversarial content.** Text that argues for its own classification can move the answer, and Egregore judges text that the agent under review wrote.
- **Act on probability.** Use the probability of the option your code acts on, not the answer alone: act on a high one, review a middling one, and do not act on a low one. Confidence is a separate signal of how spread out the distribution is.

## Open work

Whether Egregore's classifiers follow this guidance is tracked in issue #154. Until it reports, treat the option-order and question-type points as unmeasured here.

## See also

- [[Local decision models]]
- [[Decision-model lints]]
- [[triage issue]]
- [[triage review]]
- [[Project manifest]]
- [[Glossary]]
