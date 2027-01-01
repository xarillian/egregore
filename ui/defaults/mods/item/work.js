// What the page of one issue shows of its work. Every function here is pure.
import { listedThreads, subjectOf } from "./items.js";
import { isWaitingForOperator } from "./waiting.js";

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
export const firstCondition = (conditions) => conditions.find(isWaitingForOperator) ?? conditions[0] ?? null;

const WAITING_FOR = { operator: "Waiting for you", aeon: "Waiting for the aeon" };
const SHORT = {
  writing_spec: "Writing spec",
  spec_with_aeon: "In spec review",
  reviewing_change: "In adversarial review",
  ci: "CI running",
  held_by_review_triage: "Held by review triage",
  held_by_lints: "Held by the lints",
  left_to_operator: "Left to you",
  starting: "Starting",
  starts_on_play: "Starts on Play",
  just_added: "Added",
  paused_by_operator: "Paused",
  held_by_operator: "Held for you",
  approving: "Approving",
  under_specified: "Under-specified",
};
const ASKING = ["question", "spec_with_operator", "start_with_operator", "stalled_with_operator", "review_with_operator"];

export const capitalized = (text) => text.charAt(0).toUpperCase() + text.slice(1);

// A condition in a few words, or its whole reason when the page has no shorter text for it.
export function conditionText({ name, reason, waits_on }) {
  // You approved it, and it merges once the time to undo that ends.
  if (name === "held_by_operator" && waits_on !== "operator") return "Approving";
  const waiting = ASKING.includes(name) ? WAITING_FOR[waits_on] : undefined;
  return SHORT[name] ?? waiting ?? capitalized(reason);
}

const MAIN_ACTS = [
  { action: "resume", icon: "play", label: "Resume" },
  { action: "start", icon: "play", label: "Start now" },
  { action: "pause", icon: "pause", label: "Pause" },
];
const STARTS = [
  { id: "start", name: "Start now", action: "start" },
  { id: "start-skip-triage", name: "Start, skip triage", action: "start", options: { skip: ["triage"] } },
  { id: "start-skip-slots", name: "Start, skip slots", action: "start", options: { skip: ["slots"] } },
  { id: "start-skip-both", name: "Start, skip both", action: "start", options: { skip: ["triage", "slots"] } },
];
const RELEASE = { id: "release", name: "Remove the hold", action: "release" };
const REMOVE = { id: "remove", name: "Remove from the queue", action: "removeFromQueue" };
// Each of these asks the operator for an answer that a hold does not change.
const WITHOUT_HOLD = ["under_specified", "held_by_review_triage", "held_by_operator"];

export const can = ({ actions }, action) => actions.includes(action);
export const has = ({ conditions }, wanted) => conditions.some(({ name }) => name === wanted);

// What the first button of an issue does, or null when nothing starts or stops its agent now.
export const mainAct = (issue) => MAIN_ACTS.find(({ action }) => can(issue, action)) ?? null;

// What the button of the hold does, or null when the issue has none now. `isOn` marks a hold that stands.
export function holdShown(issue) {
  if (WITHOUT_HOLD.some((name) => has(issue, name))) return null;
  if (can(issue, "release")) return { action: "release", isOn: true };
  return can(issue, "hold") ? { action: "hold", isOn: false } : null;
}

// What the More menu of an issue offers. The hold is there while it has no button.
export function moreActs(issue) {
  const acts = holdShown(issue) ? [...STARTS, REMOVE] : [...STARTS, RELEASE, REMOVE];
  return acts.filter(({ action }) => can(issue, action));
}

// Whether a subject can be the issue or its pull request. One of unknown kind can be either.
function canBe(item, { project, issue, kind }) {
  if (project !== item.project) return false;
  return (kind !== "pull_request" && issue === item.issue) || (kind !== "issue" && issue === `#${item.pull_request?.number}`);
}

// Whether the listed thread alone names other work than the issue or its pull request, so that nobody has to read it.
// A subject of unknown kind with the number of either still needs a read, because an attachment can say what it is.
function isAboutOther(item, thread) {
  const named = subjectOf(thread, null, [item.project]);
  return Boolean(named) && !canBe(item, named);
}

function isAbout(item, thread, info) {
  const subject = subjectOf(thread, info, [item.project]);
  return Boolean(subject) && canBe(item, subject) && (subject.kind !== null || item.unique_key);
}

// The listed threads that wait for the operator and concern the issue, in the order of the Inbox: those whose subject
// it is, and those that put a question of its agents on the board. `infoOf` gives what `thread` read of one.
export function needsOf(item, threads, held, infoOf) {
  const asked = new Set(item.questions.filter(({ answer }) => !answer).map(({ thread }) => thread));
  return listedThreads(threads, held).filter((thread) =>
    asked.has(thread.id) || (!isAboutOther(item, thread) && isAbout(item, thread, infoOf(thread.id))));
}

// The item with the spec that waits for the operator, and the other items, with that of the thread `first` first.
export function specAndQuestions(items, first) {
  const spec = items.find(({ open }) => open.some(({ kind }) => kind === "spec_draft")) ?? null;
  const others = items.filter((item) => item !== spec);
  const isFirst = ({ thread }) => thread.id === first;
  return { spec, questions: [...others.filter(isFirst), ...others.filter((item) => !isFirst(item))] };
}

const HOLDS = ["held_by_review_triage", "held_by_lints"];

// The condition that holds the pull request, for one that `workForOperator()` does not list, such as one that only the
// lints hold.
export const holdOf = ({ conditions }) => conditions.find(({ name }) => HOLDS.includes(name)) ?? null;

function waitingView(questions, work, hold) {
  if (questions.length) return [{ id: "question", name: questions.length > 1 ? `${questions.length} questions` : "Question", waits: true }];
  if (work) return [{ id: "work", name: work.kind === "held_pull_request" ? "Review" : "Question", waits: true }];
  return hold ? [{ id: "review", name: "Review", waits: true }] : [];
}

// What `workForOperator()` lists of an issue that the operator can answer on its page.
export const answerableWork = (work, id) => work.find(({ issue }) => issue === id) ?? null;

// The tabs of the page, in order. `waits` marks those that wait for the operator. `work` is what `answerableWork` found.
export function viewsOf(item, { spec, questions }, work = null) {
  return [
    ...waitingView(questions, work, holdOf(item)),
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

// Only the aeon and the operator rule on a spec or answer a question, and the operator goes by the name of their account.
export const actorOf = (by) => (by === "aeon" ? "aeon" : "operator");

// Who approved the spec that the page shows, or null while nobody has. An issue can have a pull request before that.
export const approverOf = ({ spec }) => (spec?.ruling?.verdict === "approved" ? actorOf(spec.ruling.by) : null);

// The name of the agent that a change is about, or null when it is about the work itself.
export const nameIn = (subject) => (subject.includes("/") ? subject.slice(subject.indexOf("/") + 1) : null);

// The name of the agent that worked on the issue last, or null when none has.
export function lastAgentOf(history) {
  return history.map(({ subject }) => nameIn(subject)).findLast(Boolean) ?? null;
}
