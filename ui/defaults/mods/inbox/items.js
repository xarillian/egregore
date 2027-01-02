// What the Inbox page knows of threads, answers, and issues. Every function here is pure.

const NAMES = { operator: "You", servitor: "Agent", aeon: "Aeon", archon: "Archon" };
const ANSWERS = { approve: "Approve", refuse: "Refuse", ack: "Acknowledge", revise: "Revise" };
const MINUTE = 60_000, HOUR = 60 * MINUTE, DAY = 24 * HOUR;

export const nameOf = (role) => NAMES[role] ?? "egregore";

export function ageOf(time, now) {
  const passed = Math.max(0, now - time);
  if (passed < HOUR) return `${Math.floor(passed / MINUTE)} min`;
  if (passed < DAY) return `${Math.floor(passed / HOUR)} h`;
  return `${Math.floor(passed / DAY)} d`;
}

// The held answers to attachments, by attachment. `held` gains each answer that waits, and keeps one that ended after
// its undo time until `onBoard` finds its verdict: the board has it then, but the last read may not show it yet.
export function holdAnswers(held, answers, now, onBoard) {
  const listed = new Map(answers.filter((row) => row.attachment).map((row) => [row.attachment, row]));
  const ended = [...held].filter(([attachment, row]) => !listed.has(attachment) && now >= row.undo_until && !onBoard(row));
  const waiting = [...listed].filter(([, row]) => row.state === "waiting");
  return new Map([...ended, ...waiting]);
}

// The attachments of a listed thread that still wait for an answer of the operator.
export function openCount(thread, held) {
  const answered = [...held.values()].filter((row) => row.thread === thread.id).length;
  return Math.max(0, thread.unresolved_attachments - answered);
}

const isDismissed = (thread) => thread.dismissed_at !== null && thread.dismissed_at >= thread.last_activity_at;
const isAnswered = (thread, held) => thread.unresolved_attachments > 0 && openCount(thread, held) === 0;

const needsOperator = (thread, held) => !isDismissed(thread) && !isAnswered(thread, held);

export function listedThreads(threads, held) {
  return threads.filter((thread) => !thread.reminder && needsOperator(thread, held));
}

// The threads that a reminder keeps out of the list, and that would be in it otherwise.
export function remindedThreads(threads, held) {
  return threads.filter((thread) => thread.reminder && needsOperator(thread, held));
}

// When a reminder brings its thread back, such as "15:40" or "Tomorrow 9:00".
export function returnTime({ due_at }, now) {
  if (due_at === null) return "When something changes";
  const due = new Date(due_at);
  const time = `${due.getHours()}:${String(due.getMinutes()).padStart(2, "0")}`;
  return due.toDateString() === new Date(now).toDateString() ? time : `Tomorrow ${time}`;
}

// The pull requests and issues of `workForOperator()` that the operator has not dismissed.
export const listedWork = (work) => work.filter(({ dismissed }) => !dismissed);

// What is pinned stands above the rest. Among equals, work stands below a thread that asks or is urgent, and above one
// that is only to read.
function standsBelow(work, thread) {
  if (work.pinned !== thread.pinned) return thread.pinned;
  return thread.unresolved_attachments > 0 || thread.urgency !== "normal";
}

// The listed threads with the listed work among them, each piece ahead of the first thread it stands above. The threads
// keep their order, and so does the work of equal pins.
export function placeWork(threads, work) {
  const waiting = [...work].sort((one, other) => other.pinned - one.pinned);
  const take = (count) => waiting.splice(0, count).map((work) => ({ id: work.id, work }));
  const placed = threads.flatMap((thread) => {
    const below = waiting.findIndex((work) => standsBelow(work, thread));
    return [...take(below < 0 ? waiting.length : below), { id: thread.id, thread }];
  });
  return [...placed, ...take(waiting.length)];
}

// How many threads and pieces of work need the operator.
export function countOf(threads, held, work) {
  const asking = listedThreads(threads, held).filter((thread) => openCount(thread, held) > 0);
  return asking.length + listedWork(work).length;
}

const HOLDS = {
  review_triage: "Review triage held this change for you. CI passes.",
  awaits_reapproval: "egregore updated this change after you approved it, so it needs your approval again. CI passes.",
  operator: "You held this change for review. CI passes.",
};
const UNDER_SPECIFIED = "Issue triage marked this issue under-specified, so no agent started on it.";

// Why a pull request or an issue waits for the operator.
export const workText = ({ hold }) => HOLDS[hold] ?? UNDER_SPECIFIED;

// The reasons as a Markdown list. A reason of several lines stays one entry.
export const reasonList = (reasons) => reasons.map((reason) => `- ${reason.replaceAll("\n", "\n  ")}`).join("\n");

// QuickJS ignores the grouping of `toLocaleString`.
const grouped = (count) => String(count).replace(/\B(?=(\d{3})+$)/g, ",");

export const sizeText = ({ added, removed }) => ({ added: `+${grouped(added)}`, removed: `\u2212${grouped(removed)}` });

// The newest action that can still be undone: an answer the daemon holds, or a pin or a dismissal of work. `answers` are
// ordered from the oldest to the newest.
export function newestUndo(answers, work, now) {
  const undoable = [...answers.filter(({ state }) => state !== "not_applied"), ...work.flatMap(({ undo }) => undo ?? [])]
    .filter(({ undo_until }) => undo_until > now);
  const startOf = ({ undo_until, undo_ms }) => undo_until - undo_ms;
  return undoable.reduce((newest, row) => (newest && startOf(newest) > startOf(row) ? newest : row), null);
}

// Whether a read of the Inbox after the answer `row` ended shows a change of its thread. `before` is the thread as
// listed while the answer waited.
export function hasChanged(before, threads) {
  const after = threads.find((thread) => thread.id === before.id);
  return ["unresolved_attachments", "updated_at", "last_activity_at"].some((field) => after?.[field] !== before[field]);
}

// The item that follows `current` when `ids` no longer has it: the next one of `before`, else the one ahead of it.
export function replacementOf(current, before, ids) {
  const at = before.indexOf(current);
  const left = (candidates) => candidates.find((id) => ids.includes(id));
  return left(before.slice(at + 1)) ?? left(before.slice(0, Math.max(0, at)).reverse()) ?? null;
}

export const openAttachments = (info, held) =>
  (info?.attachments ?? []).filter((attachment) => !attachment.verdict && !held.has(attachment.id));

// The buttons that answer an attachment. `main` marks the one to draw filled.
export function choicesOf(attachment) {
  switch (attachment.kind) {
    case "poll":
      return attachment.options.map((option) => ({
        label: option,
        main: option === attachment.recommendation,
        answer: { verdict: "choice", choice: option },
      }));
    case "note":
      return [{ label: ANSWERS.ack, main: true, answer: { verdict: "ack" } }];
    default:
      return [
        { label: ANSWERS.approve, main: true, answer: { verdict: "approve" } },
        { label: ANSWERS.refuse, main: false, answer: { verdict: "refuse" }, asksReason: attachment.kind === "spec_draft" },
      ];
  }
}

export const answerName = (row) => (row.action === "choice" ? row.choice : ANSWERS[row.action]);

// The body of a thread without the text of its spec, which the daemon puts there too and the page draws by itself.
export function bodyOf(thread, info) {
  const body = thread.body.trimEnd();
  const spec = info?.attachments.find(({ kind, text }) => kind === "spec_draft" && text && body.endsWith(text.trimEnd()));
  return spec ? body.slice(0, body.length - spec.text.trimEnd().length).trimEnd() : body;
}

const specOf = (info) => info?.attachments.find(({ kind }) => kind === "spec_draft");

const LINEAR_KEY = /^[A-Z][A-Z0-9]*-\d+$/;

function splitParentRef(ref, projects) {
  const numbered = /^([^#\s]+)(#\d+)$/.exec(ref);
  if (numbered) return { project: numbered[1], issue: numbered[2] };
  const known = [...projects].sort((a, b) => b.length - a.length);
  for (const project of known) {
    if (!ref.startsWith(project)) continue;
    const issue = ref.slice(project.length);
    if (LINEAR_KEY.test(issue)) return { project, issue };
  }
  const linear = /^([^\s#]+?\/[^\s/#]*?[a-z0-9_-])([A-Z][A-Z0-9]*-\d+)$/.exec(ref);
  return linear ? { project: linear[1], issue: linear[2] } : null;
}

// The issue or pull request a thread is about: its project, its key such as "#12" or "OPS-7", and which of the two it
// is, or null when that is not known.
export function subjectOf(thread, info, projects = []) {
  const spec = specOf(info);
  if (spec) return { project: spec.repo, issue: spec.issue, kind: "issue" };
  const found = splitParentRef(thread.parent_ref ?? "", projects);
  return found ? { ...found, kind: thread.parent_kind ?? null } : null;
}

// The issue pages that a thread about `subject` links its issue numbers to. Unless that is an issue, a number in the
// thread can be that of a pull request, so it links only the issues in `uniquePages`, whose numbers no pull request has.
export function pagesFor(subject, pages, uniquePages) {
  return (subject?.kind === "issue" ? pages : uniquePages).get(subject?.project) ?? new Map();
}

// The web page of each issue that the factory lists, by the issue's key, for each project.
export function issuePages(issues) {
  const pages = new Map();
  for (const { project, issue, url } of issues) {
    if (!url) continue;
    if (!pages.has(project)) pages.set(project, new Map());
    pages.get(project).set(issue, url);
  }
  return pages;
}

const CODE = /(^ {0,3}(`{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^ {0,3}\2[`~]*[ \t]*$|(?![\s\S]))|(`+)(?!`)[\s\S]*?[^`]\3(?!`))/m;
const LINK = /!?\[[^\]]*\](?:\([^)]*\)|\[[^\]]*\])|<[^>\s]+>|https?:\/\/\S+/;
// Code and links, which keep the text that they quote.
export const QUOTED = new RegExp(`${CODE.source}|${LINK.source}`);
const ISSUE_KEY = /(?<![\w/&#])#\d+\b|(?<![\w/&#-])[A-Z][A-Z0-9]*-\d+\b/;
const PARTS = new RegExp(`${QUOTED.source}|${ISSUE_KEY.source}`, "gm");
const TITLE_KEY = new RegExp(ISSUE_KEY.source, "g");
const escapeMarkdown = (text) => text.replace(/[\\`*_{}[\]()+.!|<>~-]/g, "\\$&");

// Links each issue number that has a page. Code and links stay as they are.
export function linkIssues(markdown, pages) {
  return markdown.replace(PARTS, (part) => (pages.get(part) ? `[${part}](${pages.get(part)})` : part));
}

// A plain title as Markdown with its issue numbers linked, or null when none has a page.
export function linkTitle(title, pages) {
  if (!title.match(TITLE_KEY)?.some((key) => pages.has(key))) return null;
  let out = "", last = 0;
  for (const match of title.matchAll(TITLE_KEY)) {
    const [key] = match;
    const url = pages.get(key);
    if (!url) continue;
    out += `${escapeMarkdown(title.slice(last, match.index))}[${key}](${url})`;
    last = match.index + key.length;
  }
  return out + escapeMarkdown(title.slice(last));
}

// The lines of a file's diff in runs of one kind. `kind` is "+", "-", or "@".
export function diffRuns(lines) {
  const runs = [];
  for (const line of lines) {
    const kind = line[0], last = runs.at(-1);
    if (last?.kind === kind) last.lines.push(line);
    else runs.push({ kind, lines: [line] });
  }
  return runs;
}

// What a requested file shows when its diff has no line, or null when it has some.
export function diffNote(diff) {
  if (!diff) return "No content: approving writes nothing.";
  return diff.length ? null : "No line changes. Approving can create an empty file or change how its lines end.";
}

// The rows of a merged list read earlier, until a longer read has answered.
export const keptMerged = (kept, read) => (read.pull_requests.length ? read.pull_requests : kept);
