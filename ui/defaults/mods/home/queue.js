// What the queue lists, and in which order. Every function here is pure.
import { placeOf } from "./work.js";

const RUNNING = ["spec", "spec_review", "implementation"];

export const inQueue = ({ step }) => step !== "merged";

export const needsOperator = (issue) => inQueue(issue) && issue.conditions.some(({ waits_on }) => waits_on === "operator");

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
  return tab === "all" ? "The queue is empty." : "Nothing here.";
}

const lastPart = (project) => project.split("/").at(-1);

// The projects of the issues, each with its short name, or with its owner too when two share one.
export function projectNames(issues) {
  const projects = [...new Set(issues.map(({ project }) => project))];
  const isShared = (name) => projects.filter((project) => lastPart(project) === name).length > 1;
  return new Map(projects.map((project) => [project, isShared(lastPart(project)) ? project : lastPart(project)]));
}

// Returns how to write the key of an issue: after its project when the issues are of several.
export function keyWriter(names) {
  return ({ project, issue }) => {
    if (names.size <= 1) return issue;
    const name = names.get(project) ?? lastPart(project);
    return issue.startsWith("#") ? `${name}${issue}` : `${name} ${issue}`;
  };
}

// What the first item of the Inbox says in one paragraph: of its text, or else of what it asks.
export function firstParagraph(body, attachment) {
  const withoutHeadings = (part) => part.trim().replace(/^(#{1,6}\s.*(\n|$))+/, "").trim();
  const paragraph = body.split(/\n\s*\n/).map(withoutHeadings).find(Boolean);
  if (paragraph) return paragraph;
  if (!attachment) return "";
  return attachment.files?.[0]?.reason ?? attachment.question ?? (attachment.kind === "note" ? attachment.text : null) ?? "";
}
