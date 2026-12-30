// What happened to an issue, by step and in sentences. Every function here is pure.
import { nameIn, placeOf, reviewerOf, STEPS } from "./work.js";

const STAGES = ["spec", "implement", "repair"];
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

function sentenceOfIssue(change, reviewer) {
  const { field, new: value, reason } = change;
  if (field === "issue triage") return egregore(value === "ready" ? "Passed issue triage" : because(`Issue triage: ${value}`, reason));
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

const isSentToOperator = ({ field, new: value }) => field === "spec review" && value === "with the operator";

// Who judged the spec at `at`. The review that was open then ended on a wait for them, except that where both approve
// a spec, it goes to the operator only after the aeon approved it.
function reviewerAt({ history, steps }, at) {
  const ended = steps.find((change, index) => steps[index - 1]?.step === "spec_review" && change.at >= at);
  if (!ended || history.some((change) => isSentToOperator(change) && change.at >= at && change.at <= ended.at)) return "aeon";
  return reviewerOf(ended);
}

// Only the aeon and the operator may answer a question, and the operator goes by the name of their account.
const answererOf = (by) => (by === "aeon" ? "aeon" : "operator");

function questionEntries({ asked_at, answer }) {
  const asked = { at: asked_at, who: "agent", sentence: "Put a question on the board" };
  return answer ? [asked, { at: answer.at, who: answererOf(answer.by), sentence: `Answered: ${answer.text}` }] : [asked];
}

// Every entry of the issue, oldest first.
function entriesOf({ history, steps, questions }) {
  const changes = history.flatMap((change) => {
    const said = sentenceOf(change, reviewerAt({ history, steps }, change.at));
    return said ? [{ at: change.at, ...said }] : [];
  });
  const entered = steps[0]?.step === "queued" ? [{ at: steps[0].at, ...egregore("Entered the queue") }] : [];
  return [...entered, ...changes, ...questions.flatMap(questionEntries)].sort((a, b) => a.at - b.at);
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
