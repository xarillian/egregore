// The words that the page shows for the values of the published tables.
const HARNESSES = { claude: "Claude Code", antigravity: "Antigravity", pi: "pi" };
// The agents outside the factory. The sessions from before egregore told them apart are "other".
const OUTSIDE = "Bespoke or non-egregore";
const AGENTS = {
  spec: "Spec", implementation: "Implementation", reviewer: "Adversarial review", aeon: "Aeon", "ci-repair": "CI repair", "conflict-repair": "Conflict repair",
  "comment-handover": "Comment handover", bespoke: OUTSIDE, outside: OUTSIDE, other: OUTSIDE,
};
const RESULTS = { ready: "Ready", not_ready: "Not ready", approved: "Approved", success: "Approved", denied: "Sent back", action_required: "Held" };
const WORDS = {
  harness: HARNESSES,
  agent: AGENTS,
  review: { issue_triage: "Issue triage", review_triage: "Review triage", spec_review: "Spec review" },
  result: RESULTS,
  answered_by: { operator: "You", aeon: "Aeon" },
  answer: { approve: "Approve", refuse: "Refuse", revise: "Revise", choice: "Choice", ack: "Acknowledge", answered: "Answered" },
  kind: { repair: "Repair", improvement: "Improvement" },
  project: { other: "Other" },
};
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
// "egregore#528" and "egregore/OPS-7" as the project and the rest.
const ISSUE = /^(.+?)(?:(#\d+)|\/([A-Za-z0-9_]+-\d+))$/;

const NOT_RECORDED = "Not recorded";
export const isWork = column => column === "issue" || column === "pull_request";
export const quoted = text => `'${String(text).replaceAll("'", "''")}'`;

export function dayLabel(day) {
  const [, month, date] = /^\d{4}-(\d\d)-(\d\d)$/.exec(day) ?? [];
  return MONTHS[Number(month) - 1] ? `${MONTHS[Number(month) - 1]} ${Number(date)}` : String(day);
}

// The values that count with another one, which has the same word. The check of a pull request says "success" where a spec
// says "approved".
export const SAME = { agent: { bespoke: "other", outside: "other" }, result: { success: "approved" } };
export const merged = (column, value) => Object.hasOwn(SAME, column) && Object.hasOwn(SAME[column], value) ? SAME[column][value] : value;

// The word for `value` of the column `column`. A value that has none is shown as it is.
export function word(column, value) {
  if (value === null || value === undefined) return NOT_RECORDED;
  const text = String(value);
  if (column === "day") return dayLabel(text);
  if (column === "agent" && text.startsWith("archon:")) return text.slice("archon:".length);
  const words = WORDS[column];
  return words && Object.hasOwn(words, text) ? words[text] : text;
}

// The project that all of `names` belong to, or null when they are of several.
function sharedProject(names) {
  const projects = new Set(names.filter(name => name !== null).map(name => ISSUE.exec(name)?.[1] ?? null));
  return projects.size === 1 ? [...projects][0] : null;
}

// Issue and pull request names, short when all of a chart's are in one project, and with their titles.
export class WorkNames {
  constructor(names, titles = new Map()) {
    this.project = sharedProject(names);
    this.titles = titles;
  }

  short(name) {
    const [, project, number, key] = ISSUE.exec(name) ?? [];
    return project !== undefined && project === this.project ? number ?? key : String(name);
  }

  long(name) {
    const title = this.titles.get(name);
    return title ? `${this.short(name)} ${title}` : this.short(name);
  }
}

const grouped = n => String(n).replace(/\B(?=(\d{3})+$)/g, ",");

// A number as a chart prints it, such as "1.8M", "56k", or "6,478".
export function short(n) {
  if (n < 0) return `-${short(-n)}`;
  // At 999,950 and above, one decimal of a million rounds to 1M.
  if (n >= 999_500) return `${(n / 1e6).toFixed(n >= 1e8 ? 0 : 1).replace(/\.0$/, "")}M`;
  if (n >= 1e4) return `${Math.round(n / 1e3)}k`;
  if (n >= 1e3) return grouped(Math.round(n));
  return n % 1 ? n.toFixed(n < 10 ? 1 : 0) : String(n);
}

// A number as a table of a person's own query prints it.
export function exact(n) {
  const [whole, part] = (n % 1 ? Math.abs(n).toFixed(2) : String(Math.abs(n))).split(".");
  return `${n < 0 ? "-" : ""}${/^\d+$/.test(whole) ? grouped(whole) : whole}${part ? `.${part}` : ""}`;
}
