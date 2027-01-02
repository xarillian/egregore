// The conditions of a `[queue]` table: which of them the Filter panel shows, and how a press changes the table. Draws
// nothing, so tests can run it alone.

const DEFAULT_ASSIGNEES = ["@daemon", "@maintainer", "@none"];
const PEOPLE = { "@daemon": "egregore", "@maintainer": "You", "@none": "Nobody" };

// Each condition with its name in a row and in the menu that adds it. `on` lists the trackers that take it, when not all do.
const CONDITIONS = [
  { key: "priority", name: "Priority", adds: "Priority" },
  { key: "labels", name: "With", adds: "With a label" },
  { key: "exclude_labels", name: "Without", adds: "Without a label" },
  { key: "status", name: "Status", adds: "Status", on: ["github", "linear"] },
  { key: "creator", name: "Opened by", adds: "Opened by" },
  { key: "assignee", name: "Assigned to", adds: "Assigned to" },
  { key: "raw", name: "Search", adds: "Tracker search" },
  { key: "project", name: "Project", adds: "Project", on: ["github", "linear"] },
];
export const KEYS = [...CONDITIONS.map(({ key }) => key), "unfiltered"];

// egregore's parser refuses an empty table, so a table without keys is no filter.
export const hasFilter = (queue) => Object.keys(queue).length > 0;

const hasSame = (a, b) => a.length === b.length && a.every((item) => b.includes(item));
const isEmpty = (value) => value === null || value === false || value.length === 0;

// `unfiltered` takes only `assignee` beside it.
function offered({ key, on }, queue, tracker) {
  if (queue.unfiltered) return key === "assignee";
  return !on || on.includes(tracker);
}

function isShown({ key }, queue, added) {
  if (key === "priority" || key === added) return true;
  return key === "assignee" ? !hasSame(assignees(queue), DEFAULT_ASSIGNEES) : key in queue;
}

// The conditions that take a row: Priority, those in use, and the one that was just added.
export const shownRows = (queue, tracker, added) =>
  CONDITIONS.filter((condition) => (offered(condition, queue, tracker) || condition.key in queue) && isShown(condition, queue, added));

export const leftToAdd = (queue, tracker, added) =>
  CONDITIONS.filter((condition) => offered(condition, queue, tracker) && !isShown(condition, queue, added));

// The table with `value` at `key`. An empty value removes the key.
export function withKey(queue, key, value) {
  const { [key]: _old, ...rest } = queue;
  return isEmpty(value) ? rest : { ...rest, [key]: value };
}

// `list` with `item` put in or taken out. The items of the `saved` list come back in its order, so that a change and its
// opposite leave nothing to save.
export function flipped(list, item, saved = []) {
  const next = list.includes(item) ? list.filter((other) => other !== item) : [...list, item];
  return hasSame(next, saved) ? saved : next;
}

export const assignees = (queue) => queue.assignee ?? DEFAULT_ASSIGNEES;

// The table with these assignees. The three that egregore takes by default need no key, unless the `saved` table has one.
export const withAssignee = (queue, picked, saved) =>
  withKey(queue, "assignee", !("assignee" in saved) && hasSame(picked, DEFAULT_ASSIGNEES) ? [] : picked);

// The three that can always be picked, then each user that the table names.
export function people(queue) {
  const users = assignees(queue).filter((id) => !(id in PEOPLE));
  return [...DEFAULT_ASSIGNEES, ...users].map((id) => ({ id, name: PEOPLE[id] ?? id, isUser: !(id in PEOPLE) }));
}

// The table that takes every issue, or the conditions of `before`, with who an issue is assigned to in `queue`.
export const everything = (queue, isOn, before = {}) =>
  withKey(isOn ? { unfiltered: true } : before, "assignee", queue.assignee ?? []);

const SEARCHES = { github: 'milestone:"v2"', gitlab: "milestone=v2", forgejo: "milestones=v2", linear: '{"estimate": {"eq": 3}}' };
const PROJECTS = { github: "owner/number", linear: "Project name" };

// What the empty text box of a condition shows: a value that the parser takes for this tracker.
export const exampleOf = (key, tracker) => ({ raw: SEARCHES, project: PROJECTS })[key][tracker] ?? "";

// The labels that a filter can still name. The priorities have a row of their own.
export function labelsLeft(labels, queue, priorities) {
  const taken = [...priorities, ...(queue.labels ?? []), ...(queue.exclude_labels ?? [])];
  return labels.filter((label) => !taken.includes(label));
}

export const matchText = (open, passing) => `${passing} of ${open} issues match`;
