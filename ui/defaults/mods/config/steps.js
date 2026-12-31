// The steps that an issue passes through, the arrows between them, and how many issues are at each. Draws nothing, so
// tests can run it alone.
import { HARNESSES, approver, forge, hasSlots, judge } from "./settings.js";
import { isWaitingForOperator } from "./waiting.js";

const never = () => false;
const noSpec = (v, p) => v.value(p, ["spec", "enabled"]) !== true;
const REVIEW = {
  aeon: { who: ["aeon"], what: "The aeon approves the spec or sends it back to the agent that wrote it." },
  operator: { who: ["you"], what: "You approve the spec or send it back to the agent that wrote it." },
  both: { who: ["aeon", "you"], what: "The aeon reviews the spec, and then you do. Each of you approves it or sends it back to the agent that wrote it." },
};
// The limit also covers conflicts and the changes that review triage sends back.
const noRepair = (v, p) => v.value(p, ["ci", "max_repair_attempts"]) === 0;

// `who` acts in the step and `what` says how, unless a setting decides both. `column` and `row` place it, `page` holds its settings, and `prompts` are sent in it.
export const STEPS = [
  { id: "queue", name: "Queue", who: "egregore", column: 1, row: 0, what: "Issues that match the filter, and issues you add.", isOff: never },
  { id: "issues", name: "Issue triage", who: "egregore", column: 1, row: 1, what: "Judges whether an issue is clear enough to start.", isOff: (v, p) => judge(v, p, "classifier") === "none", page: "issues", prompts: ["classify_prompt"] },
  { id: "backlog", name: "Backlog", who: "you", column: 0, row: 1, what: "Issues here wait for you to mark them ready.", isOff: never },
  { id: "spec", name: "Spec", who: "agent", column: 1, row: 2, what: "An agent reads the issue and the code, and writes a plan.", isOff: noSpec, page: "spec", prompts: ["daemon_spec_prompt", "denied_spec_section", "spec_denied_message"] },
  { id: "specreview", name: "Spec review", column: 1, row: 3, isOff: noSpec, prompts: ["spec_review_request_message"] },
  { id: "stall", name: "Stall watch", who: "egregore", column: 2, row: 3, what: "Nudges an agent that stops making progress, then restarts its session, then asks you.", isOff: never, prompts: ["nudge", "resume", "stalled_agent_section", "stalled_repair_prompt"] },
  { id: "build", name: "Implementation", who: "agent", column: 1, row: 4, what: "An agent writes the change in the issue's worktree.", isOff: never, page: "build", prompts: ["daemon_kickoff_prompt", "kickoff_spec_section", "kickoff_review_passes_section", "decisions_prompt", "implementation-flow", "commit-standards"] },
  { id: "comments", name: "Comments", who: "you", column: 0, row: 4, what: "Your comment on the issue or on the change goes to its agent.", isOff: never, prompts: ["comment_message", "comment_handover_prompt"] },
  { id: "adversarial", name: "Adversarial review", who: "agent", column: 1, row: 5, what: "A second agent reviews the change. The implementation agent decides which findings to act on.", isOff: (v, p) => v.value(p, ["adversarial_review", "enabled"]) !== true, page: "adversarial", prompts: ["kickoff_adversarial_review_section", "reviewer_prompt", "nudge_no_report", "review_report_message", "review_over_message", "kickoff_reviews_so_far_section"] },
  { id: "pr", name: "Pull request", who: "agent", column: 1, row: 6, what: "The agent opens it and ends its turn.", isOff: never, prompts: ["pr-authoring"] },
  { id: "closed", name: "Closed, not merged", who: "you", column: 0, row: 6, what: "If you close a change without merging it, the issue goes to the backlog.", isOff: never },
  { id: "conflict", name: "Conflict repair", who: "agent", column: 2, row: 6, what: "An agent merges the target branch in and resolves the conflicts.", isOff: noRepair, prompts: ["conflict_message", "conflict_repair_prompt"] },
  { id: "ci", name: "CI", who: "egregore", column: 1, row: 7, what: "The project's own checks and its lints.", isOff: never, page: "lints" },
  { id: "cirepair", name: "CI repair", who: "agent", column: 2, row: 7, what: "An agent fixes a failed check.", isOff: noRepair, page: "ci", prompts: ["ci_repair_message", "lint_repair_message", "ci_repair_prompt"] },
  { id: "review", name: "Review triage", who: "egregore", column: 1, row: 8, what: "Fixed rules, then the judge, decide whether you need to look.", isOff: never, page: "review", prompts: ["classify_prompt", "verdict_message"] },
  { id: "fix", name: "Review repair", who: "agent", column: 0, row: 8, what: "If review triage sends a change back, the agent fixes the problems that it found.", isOff: noRepair, prompts: ["sent_back_message", "ci_repair_prompt"] },
  { id: "yours", name: "Review", who: "you", column: 2, row: 8, what: "Changes that review triage holds wait for you.", isOff: never },
  { id: "merge", name: "Merge queue", who: "egregore", column: 1, row: 9, what: "Brings each passing branch up to date, then merges it.", isOff: (v, p) => (v.value(p, ["review", "auto_merge"]) ?? "off") === "off", page: "merge", prompts: ["branch_update_message"] },
  { id: "merged", name: "Merged", who: null, column: 1, row: 10, what: "", isOff: never },
];
const ROWS = 1 + Math.max(...STEPS.map(step => step.row));

export const nameOf = (step, v, p) => step.id === "pr" && forge(v, p) === "gitlab" ? "Merge request" : step.name;

// Who acts in a step, in order, and what they do.
export function acts(step, v, p) {
  if (step.id === "specreview") return REVIEW[approver(v, p)] ?? REVIEW.aeon;
  return { who: step.who ? [step.who] : [], what: step.what };
}

// The aeon is sent no request to review a spec that only the operator approves.
export const promptsOf = (step, v, p) => step.id === "specreview" && approver(v, p) === "operator" ? [] : step.prompts ?? [];

// The harnesses that agents run on, whose stall limits the watch uses.
export const watched = v => HARNESSES.filter(([harness]) => hasSlots(v, harness));

export const NODE = { width: 172, height: 42 };
const [LEFT, TOP, ACROSS, DOWN] = [21, 1, 208, 64];
export const CHART = { width: ACROSS * 2 + NODE.width + 23, height: DOWN * (ROWS - 1) + NODE.height + 2 };

const left = column => LEFT + column * ACROSS;
const right = column => left(column) + NODE.width;
const center = column => left(column) + NODE.width / 2;
const top = row => TOP + row * DOWN;
const bottom = row => top(row) + NODE.height;
const middle = row => top(row) + NODE.height / 2;
export const corner = step => [left(step.column), top(step.row)];

// Each arrow as the points it passes through. The last one is its head.
const down = row => [[center(1), bottom(row)], [center(1), top(row + 1) - 2]];
const there = row => [[right(1), middle(row) - 6], [left(2) - 2, middle(row) - 6]];
const back = row => [[left(2), middle(row) + 6], [right(1) + 2, middle(row) + 6]];
const toLeft = row => [[left(1), middle(row)], [right(0) + 2, middle(row)]];
const around = (from, to, dy) => [[left(1), middle(from)], [left(1) - 21, middle(from)], [left(1) - 21, middle(to) + dy], [left(1) - 2, middle(to) + dy]];

const TO_BACKLOG = toLeft(1);
const ARROWS = [
  ...Array.from({ length: ROWS - 1 }, (_, row) => down(row)),
  TO_BACKLOG,
  // The backlog goes back to the queue.
  [[center(0), top(1)], [center(0), middle(0)], [left(1) - 2, middle(0)]],
  // A spec that shows the issue is unclear sends it to the backlog, and a denied one goes back to its agent.
  [[left(1), middle(2) - 8], [center(0), middle(2) - 8], [center(0), bottom(1) + 2]],
  around(3, 2, 8),
  // The stall watch acts on both agents.
  [[center(2), top(3)], [center(2), middle(2)], [right(1) + 2, middle(2)]],
  [[center(2), bottom(3)], [center(2), middle(4)], [right(1) + 2, middle(4)]],
  [[right(0), middle(4)], [left(1) - 2, middle(4)]],
  // The findings of the adversarial review go back to the implementing agent.
  around(5, 4, 12),
  // A closed change sends its issue to the backlog.
  toLeft(6),
  [[left(0), middle(6)], [4, middle(6)], [4, middle(1)], [left(0) - 2, middle(1)]],
  there(6), back(6), there(7), back(7), there(8), back(8),
  // A repaired change goes through CI again, and so does one that the merge queue brought up to date.
  toLeft(8),
  [[center(0), top(8)], [center(0), middle(7) - 7], [left(1) - 2, middle(7) - 7]],
  around(9, 7, 8),
];

// Triage sends a failed issue to the backlog only when its setting moves it.
const staysInQueue = (v, p) => ["comment", "none"].includes(v.value(p, ["triage", "on_fail"]));
export const arrows = (v, p) => ARROWS.filter(arrow => arrow !== TO_BACKLOG || !staysInQueue(v, p));

const has = (issue, ...names) => issue.conditions.some(condition => names.includes(condition.name));
const STEP_NODES = { queued: "queue", spec: "spec", spec_review: "specreview", implementation: "build", merged: "merged" };

// The step where one issue is. The first rule that matches decides.
export function placeOf(issue) {
  if (has(issue, "not_ready", "under_specified")) return "backlog";
  if (has(issue, "start_with_operator")) return "issues";
  if (has(issue, "stalled_with_operator")) return "stall";
  if (has(issue, "reviewing_change", "review_with_operator", "reviewer_awaits_operator")) return "adversarial";
  if (issue.step !== "pull_request") return STEP_NODES[issue.step] ?? null;
  if (has(issue, "fixing_ci", "ci_repair_delay")) return "cirepair";
  if (has(issue, "resolving_conflict")) return "conflict";
  if (has(issue, "answering_review")) return "fix";
  if (issue.conditions.some(isWaitingForOperator)) return "yours";
  if (has(issue, "review_triage")) return "review";
  if (has(issue, "merge")) return "merge";
  return "ci";
}

// How many issues of a project are at each step.
export function counts(issues, project) {
  const found = {};
  for (const issue of issues) {
    const at = issue.project === project ? placeOf(issue) : null;
    if (at) found[at] = (found[at] ?? 0) + 1;
  }
  return found;
}
