// What the queue lists, and in which order. Every function here is pure.
import { isWaitingForOperator } from "./waiting.js";
import { placeOf } from "./work.js";

const RUNNING = ["spec", "spec_review", "implementation"];

export const inQueue = ({ step }) => step !== "merged";

export const needsOperator = (issue) => inQueue(issue) && issue.conditions.some(isWaitingForOperator);

export const TABS = [
  { id: "all", name: "All", lists: inQueue },
  { id: "operator", name: "Needs you", lists: needsOperator },
  { id: "queued", name: "Queued", lists: ({ step }) => step === "queued" },
  { id: "running", name: "Running", lists: ({ step }) => RUNNING.includes(step) },
  { id: "review", name: "In review", lists: ({ step }) => step === "pull_request" },
  { id: "merged", name: "Merged", lists: (issue) => !inQueue(issue) },
];

const numberOf = ({ issue }) => Number(/\d+$/.exec(issue)?.[0] ?? 0);
const newestFirst = (a, b) => numberOf(b) - numberOf(a);

const activeFirst = (a, b) =>
  needsOperator(b) - needsOperator(a) || placeOf(b.step) - placeOf(a.step) || newestFirst(a, b);

// `compare` is null for the order in which egregore takes the issues, which `work()` has already.
export const SORTS = [
  { id: "active", name: "Active first", compare: activeFirst },
  { id: "priority", name: "Priority", compare: null },
  { id: "newest", name: "Newest", compare: newestFirst },
  { id: "oldest", name: "Oldest", compare: (a, b) => newestFirst(b, a) },
];

const START = { tab: "all", sort: "active", find: "", labels: false, number: true };

// The remembered view of the queue. Whatever is missing or unknown in it starts over.
export function viewFrom(text) {
  let kept;
  try {
    kept = { ...START, ...JSON.parse(text) };
  } catch {
    return { ...START };
  }
  const known = (all, id) => all.some((one) => one.id === id);
  return {
    tab: known(TABS, kept.tab) ? kept.tab : START.tab,
    sort: known(SORTS, kept.sort) ? kept.sort : START.sort,
    find: String(kept.find),
    labels: kept.labels === true,
    number: kept.number !== false,
  };
}

function matches({ title, project, issue, labels }, find) {
  const text = find.trim().toLowerCase();
  // A row can show the key as `web#7` or `web OPS-7`.
  return [title ?? "", `${project}${issue}`, `${project} ${issue}`, ...labels].some((part) => part.toLowerCase().includes(text));
}

// The issues of `work()` that the queue shows, in their order there.
export function listedIssues(issues, { tab, sort, find }) {
  const { lists } = TABS.find(({ id }) => id === tab);
  const { compare } = SORTS.find(({ id }) => id === sort);
  const listed = issues.filter(lists).filter((issue) => matches(issue, find));
  return compare ? listed.sort(compare) : listed;
}

export function emptyText({ tab, find }) {
  if (find.trim()) return `Nothing in the queue matches "${find.trim()}".`;
  return tab === "all" ? "The queue is empty here. Add an issue or widen the filter." : "Nothing here.";
}

// Returns the parts of a Markdown text between its empty lines. An empty line in a code block does not end a part.
function paragraphs(body) {
  const parts = [[]];
  let fence = null;
  for (const line of body.split("\n")) {
    const mark = /^ {0,3}(`{3,}|~{3,})/.exec(line)?.[1];
    if (!fence) fence = mark ?? null;
    else if (mark?.startsWith(fence)) fence = null;
    if (fence || line.trim()) parts.at(-1).push(line);
    else parts.push([]);
  }
  return parts.map((lines) => lines.join("\n"));
}

// What the first item of the Inbox says in one paragraph: the question that its buttons answer when its title is another
// text, or else the start of its body, or else what it asks.
export function firstParagraph(title, body, attachment) {
  if (attachment?.kind === "poll" && attachment.question !== title) return attachment.question;
  const withoutHeadings = (part) => part.trim().replace(/^(#{1,6}\s.*(\n|$))+/, "").trim();
  const paragraph = paragraphs(body).map(withoutHeadings).find(Boolean);
  if (paragraph) return paragraph;
  return attachment?.files?.[0]?.reason ?? (attachment?.kind === "note" ? attachment.text : "");
}
