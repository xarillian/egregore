// What the page of one issue shows of its work. Every function here is pure.
import { listedThreads, subjectOf } from "./items.js";

// `share` is how wide a step is beside the others.
export const STEPS = [
  { step: "queued", name: "Queued", share: 1 },
  { step: "spec", name: "Spec", share: 0.8 },
  { step: "spec_review", name: "Spec review", share: 0.9 },
  { step: "implementation", name: "Implementation", share: 1.9 },
  { step: "pull_request", name: "Pull request", share: 1 },
  { step: "merged", name: "Merged", share: 1 },
];

export const placeOf = (step) => STEPS.findIndex((known) => known.step === step);

const STAGES = { spec: "spec", spec_review: "spec", implementation: "implement", pull_request: "repair" };

// The live agent whose work fits the step, else the one that came last.
export const agentOf = ({ step, agents }) => agents.find(({ stage }) => stage === STAGES[step]) ?? agents.at(-1) ?? null;

// The condition the head of the page names: what waits for the operator, else the first.
export const firstCondition = (conditions) => conditions.find(({ waits_on }) => waits_on === "operator") ?? conditions[0] ?? null;

const WAITING_FOR = { operator: "Waiting for you", aeon: "Waiting for the aeon" };
const SHORT = {
  writing_spec: "Writing spec",
  spec_with_aeon: "In spec review",
  ci: "CI running",
  held_by_review_triage: "Held by review triage",
  held_by_lints: "Held by the lints",
};
const ASKING = ["question", "file_request", "spec_with_operator"];

export const capitalized = (text) => text.charAt(0).toUpperCase() + text.slice(1);

// A condition in a few words, or its whole reason when the page has no shorter text for it.
export function conditionText({ name, reason, waits_on }) {
  const waiting = ASKING.includes(name) ? WAITING_FOR[waits_on] : undefined;
  return SHORT[name] ?? waiting ?? capitalized(reason);
}

// Whether the listed thread alone names other work than the issue or its pull request, so that nobody has to read it.
function isAboutOther(item, thread) {
  const named = subjectOf(thread, null);
  return Boolean(named) && (named.project !== item.project || ![item.issue, `#${item.pull_request?.number}`].includes(named.issue));
}

// A thread by the factory without a spec names a pull request, in the form in which others name an issue.
function isAbout(item, thread, info) {
  const subject = subjectOf(thread, info);
  if (subject?.project !== item.project) return false;
  const isSpec = info?.attachments.some(({ kind }) => kind === "spec_draft");
  const key = thread.author_role === "factory" && !isSpec ? `#${item.pull_request?.number}` : item.issue;
  return subject.issue === key;
}

// The listed threads that wait for the operator and concern the issue, in the order of the Inbox: those whose subject
// it is, and those that put a question of its agents on the board. `infoOf` gives what `thread` read of one.
export function needsOf(item, threads, held, infoOf) {
  const asked = new Set(item.questions.filter(({ answer }) => !answer).map(({ thread }) => thread));
  return listedThreads(threads, held).filter((thread) =>
    asked.has(thread.id) || (!isAboutOther(item, thread) && isAbout(item, thread, infoOf(thread.id))));
}

// The item with the spec that waits for the operator, and the other items.
export function specAndQuestions(items) {
  const spec = items.find(({ open }) => open.some(({ kind }) => kind === "spec_draft")) ?? null;
  return { spec, questions: items.filter((item) => item !== spec) };
}

const HOLDS = ["held_by_review_triage", "held_by_lints"];

// The condition that holds the pull request for a review of the operator on the forge.
export const holdOf = ({ conditions }) => conditions.find(({ name }) => HOLDS.includes(name)) ?? null;

function waitingView(questions, hold) {
  if (questions.length) return [{ id: "question", name: questions.length > 1 ? `${questions.length} questions` : "Question", waits: true }];
  return hold ? [{ id: "review", name: "Review", waits: true }] : [];
}

// The tabs of the page, in order. `waits` marks those that wait for the operator.
export function viewsOf(item, { spec, questions }) {
  return [
    ...waitingView(questions, holdOf(item)),
    ...(placeOf(item.step) > 0 ? [{ id: "session", name: "Session", waits: false }] : []),
    ...(item.spec || spec ? [{ id: "spec", name: "Spec", waits: Boolean(spec) }] : []),
  ];
}

// Changes when the issue moves on, or when another thread waits first. A picked tab stays until then.
export const pickMark = (item, needs) => `${item.step} ${needs[0]?.id ?? ""}`;

export function viewShown(views, step, picked, mark) {
  const has = (wanted) => views.some(({ id }) => id === wanted);
  if (picked?.mark === mark && has(picked.view)) return picked.view;
  const waiting = views.find(({ waits }) => waits)?.id;
  return waiting ?? (step === "spec_review" && has("spec") ? "spec" : views[0]?.id ?? null);
}

// Who judged the spec in the review that the issue left with `change`.
export const reviewerOf = (change) => (change.waited_on === "operator" ? "operator" : "aeon");

// Who approved the spec: "operator" or "aeon", or null when the steps do not tell.
export function approverOf(steps) {
  const left = steps.findLastIndex(({ step }) => step === "spec_review") + 1;
  return left && steps[left] ? reviewerOf(steps[left]) : null;
}

// The name of the agent that a change is about, or null when it is about the work itself.
export const nameIn = (subject) => (subject.includes("/") ? subject.slice(subject.indexOf("/") + 1) : null);

// The name of the agent that worked on the issue last, or null when none has.
export function lastAgentOf(history) {
  return history.map(({ subject }) => nameIn(subject)).findLast(Boolean) ?? null;
}
