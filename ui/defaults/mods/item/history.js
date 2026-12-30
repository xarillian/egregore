// What happened to an issue, by step and in sentences. Every function here is pure.
import { actorOf, nameIn, placeOf, STEPS } from "./work.js";

const STAGES = ["spec", "implement", "repair"];
const RULINGS = ["approved", "revised", "denied"];
const LEFT_OUT = ["wait", "label", "stage", "review", "comment", "told"];
const LEFT_OUT_OF_AGENTS = ["state", "outcome", "told"];
const PULL_REQUEST_STATES = { open: "Opened the pull request", merged: "Merged", closed: "Closed the pull request" };

const because = (sentence, reason) => (reason ? `${sentence}: ${reason}` : sentence);
const egregore = (sentence) => ({ who: "egregore", sentence });
const agent = (sentence) => ({ who: "agent", sentence });
const unknown = ({ field, new: value, reason }) => egregore(`${field}: ${value ?? "none"}${reason ? ` (${reason})` : ""}`);

function sentenceOfAgent(change) {
  const { subject, field } = change;
  if (STAGES.includes(field)) return agent(`${nameIn(subject)} started`);
  return LEFT_OUT_OF_AGENTS.includes(field) ? null : { ...unknown(change), who: "agent" };
}

function sentenceOfPullRequest(change) {
  const { field, new: value, reason } = change;
  switch (field) {
    case "state":
      if (!PULL_REQUEST_STATES[value]) return unknown(change);
      return { who: value === "open" ? "agent" : "egregore", sentence: PULL_REQUEST_STATES[value] };
    case "CI":
      if (value === "unfinished") return null;
      return value === "passed" ? egregore("CI passed") : value === "failed" ? egregore(because("CI failed", reason)) : unknown(change);
    case "head":
      return agent("Pushed a commit");
    case "review triage":
      if (value === "sent back") return egregore(because("Review triage sent it back to the agent", reason));
      return egregore(value === "passed" ? "Passed review triage" : because("Review triage held it for you", reason));
    case "lints":
      return egregore(because("The lints held it for you", reason));
    default:
      return unknown(change);
  }
}

function sentenceOfReview(change, reviewer) {
  const { new: value, reason } = change;
  switch (value) {
    case "with the operator": return egregore("Put the spec on the board for you");
    case "approved": return { who: reviewer, sentence: "Approved the spec" };
    case "revised": return { who: reviewer, sentence: "Approved the spec with changes" };
    case "denied": return { who: reviewer, sentence: because("Sent the spec back", reason) };
    case "asked": return egregore("Asked the aeon to review the spec");
    default: return unknown(change);
  }
}

function sentenceOfIssueTriage(value, reason) {
  if (value === "ready") return "Passed issue triage";
  // The value goes on with the id of the thread.
  return because(value.startsWith("asked the operator") ? "Asked you whether to start it" : `Issue triage: ${value}`, reason);
}

function sentenceOfIssue(change, reviewer) {
  const { field, new: value, reason } = change;
  if (field === "issue triage") return egregore(sentenceOfIssueTriage(value, reason));
  if (field === "spec" && value === "submitted") return agent("Submitted the spec");
  if (field === "spec" && value === "sent back") return agent(because("Sent the issue back", reason));
  if (field === "spec review") return sentenceOfReview(change, reviewer);
  return unknown(change);
}

// Who did a change and what it was, or null for one that the page leaves out. `reviewer` judged the spec.
export function sentenceOf(change, reviewer = "aeon") {
  if (change.subject.includes("/")) return sentenceOfAgent(change);
  if (LEFT_OUT.includes(change.field)) return null;
  return change.subject.startsWith("PR ") ? sentenceOfPullRequest(change) : sentenceOfIssue(change, reviewer);
}

// The ledger records a ruling a moment after the board stores it.
const RECORDED_WITHIN = 5000;
const isRecordOf = (ruling, { field, new: value, at }) =>
  field === "spec review" && RULINGS.includes(value) && Math.abs(at - ruling.at) <= RECORDED_WITHIN;

// Who gave the ruling that `change` records. One that is not the last word came from the aeon.
const reviewerAt = (ruling, change) => (ruling && isRecordOf(ruling, change) ? actorOf(ruling.by) : "aeon");

// The ruling on the latest spec when the ledger has no record of it, as for one that the operator gave on the board.
function rulingEntries(ruling, history) {
  if (!ruling || history.some((change) => isRecordOf(ruling, change))) return [];
  const { verdict, by, reason, at } = ruling;
  return [{ at, ...sentenceOfReview({ new: verdict, reason }, actorOf(by)) }];
}

function questionEntries({ asked_at, answer }) {
  const asked = { at: asked_at, who: "agent", sentence: "Put a question on the board" };
  return answer ? [asked, { at: answer.at, who: actorOf(answer.by), sentence: `Answered: ${answer.text}` }] : [asked];
}

// Every entry of the issue, oldest first.
function entriesOf({ history, steps, questions, spec }) {
  const ruling = spec?.ruling;
  const changes = history.flatMap((change) => {
    const said = sentenceOf(change, reviewerAt(ruling, change));
    return said ? [{ at: change.at, ...said }] : [];
  });
  const entered = steps[0]?.step === "queued" ? [{ at: steps[0].at, ...egregore("Entered the queue") }] : [];
  return [...entered, ...changes, ...rulingEntries(ruling, history), ...questions.flatMap(questionEntries)].sort((a, b) => a.at - b.at);
}

// The visits of the issue to each step, newest first: its name, how long it took, and what happened in it, newest
// first. Without steps, one visit without a name holds every entry.
export function historyOf(item, now) {
  const steps = [...item.steps].sort((a, b) => a.at - b.at);
  const visits = steps.map(({ step, at }, index) => ({
    name: STEPS[placeOf(step)]?.name ?? step, took: Math.max(0, (steps[index + 1]?.at ?? now) - at), entries: [],
  }));
  if (!visits.length) visits.push({ name: null, entries: [] });
  for (const entry of entriesOf({ ...item, steps })) {
    // An entry from before the first step belongs to it: an upgraded ledger learns the step late.
    visits[Math.max(0, steps.findLastIndex(({ at }) => at <= entry.at))].entries.unshift(entry);
  }
  return visits.reverse();
}
