// The names an operator can type after `@` in a reply. Every function here is pure. `names` is what `mentionNames()` lists.
import { QUOTED } from "./items.js";

const WORK = /^(?:issue-(?:[A-Za-z]\w*-)?|pr-)\d+$/;
const MENTION = new RegExp(`${QUOTED.source}|(?<![\\w-])@([\\w-]+)`, "gm");

// What is typed after the `@` that the caret stands behind, or null when it stands behind none.
export const typedAt = (text, caret) => /(?:^|\s)@([\w-]*)$/.exec(text.slice(0, caret))?.[1] ?? null;

// The project whose agents a reply on the thread names first.
export const projectOf = (thread, subject, names) =>
  subject?.project ?? names.find(({ project }) => project?.replaceAll("/", "-") === thread.board)?.project ?? null;

// The names that match `typed`, with those that begin with it first and the one that is it before them. Of the agents that
// share a name it keeps the one in `project`, or else the first.
export function matching(names, typed, project) {
  const wanted = typed.toLowerCase();
  const nearest = (row) => {
    const same = names.filter(({ name }) => name === row.name);
    return row === (same.find((other) => other.project === project) ?? same[0]);
  };
  const distance = ({ name }) => {
    const lower = name.toLowerCase();
    return lower === wanted ? 0 : lower.startsWith(wanted) ? 1 : 2;
  };
  return names
    .filter((row) => nearest(row) && `${row.name} ${row.about}`.toLowerCase().includes(wanted))
    .sort((a, b) => distance(a) - distance(b));
}

// The row to pick first, or -1 for none when `typed` already names work that no row is, such as `issue-5` over `issue-52`.
export const firstPick = (rows, typed) => (WORK.test(typed) && rows[0]?.name !== typed ? -1 : 0);

// The text with `name` in place of the one the caret stands in, and the caret behind it.
export function withName(text, caret, name) {
  const before = `${text.slice(0, caret - typedAt(text, caret).length)}${name} `;
  return { text: before + text.slice(caret).replace(/^[\w-]*\s*/, ""), caret: before.length };
}

// The Markdown with each mention bold, and where the mentions are in it. Code and links stay as they are.
export function markMentions(markdown, names) {
  const known = new Set(names.filter(({ kind }) => kind !== "agent").map(({ name }) => name));
  const ranges = [];
  let grown = 0;
  const text = markdown.replace(MENTION, (part, ...found) => {
    const [name, at] = found.slice(-3);
    if (!name || !(known.has(name) || WORK.test(name))) return part;
    const marked = `__${part}__`;
    ranges.push({ start: at + grown, end: at + grown + marked.length });
    grown += marked.length - part.length;
    return marked;
  });
  return { text, ranges };
}
