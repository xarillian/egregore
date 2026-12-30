import { expect, test } from "bun:test";
import { Engagement } from "../defaults/mods/inbox/engagement.js";
import {
  ageOf, bodyOf, choicesOf, countOf, diffNote, diffRuns, hasChanged, holdAnswers, issuePages, linkIssues, linkTitle, listedThreads, nameOf,
  openAttachments, openCount, pagesFor, remindedThreads, replacementOf, returnTime, subjectOf,
} from "../defaults/mods/inbox/items.js";
import { firstPick, markMentions, matching, projectOf, typedAt, withName } from "../defaults/mods/inbox/mentions.js";

const thread = (id: string, more = {}) => ({
  id, unresolved_attachments: 1, dismissed_at: null, updated_at: 5, last_activity_at: 5, parent_ref: null, ...more,
});
const waiting = (thread: string, attachment: string | null, more = {}) => ({
  id: "1", thread, attachment, action: "approve", state: "waiting", undo_until: 100, ...more,
});
const held = (...rows: ReturnType<typeof waiting>[]) => holdAnswers(new Map(), rows, 0, () => false);
const never = () => false;

test("a thread leaves the list once each of its open attachments has an answer that waits", () => {
  const threads = [thread("one"), thread("two", { unresolved_attachments: 2 }), thread("read", { unresolved_attachments: 0 })];
  const listed = (...rows: ReturnType<typeof waiting>[]) => listedThreads(threads, held(...rows)).map(({ id }) => id);

  expect(listed()).toEqual(["one", "two", "read"]);
  expect(listed(waiting("one", "a"), waiting("two", "b"))).toEqual(["two", "read"]);
  expect(listed(waiting("two", "b"), waiting("two", "c"))).toEqual(["one", "read"]);
  expect(listed(waiting("one", "a", { state: "not_applied" }), waiting("one", null, { action: "reply" }))).toEqual(["one", "two", "read"]);
});

test("a dismissed thread stays hidden until it has new activity", () => {
  const dismissed = (dismissed_at: number) => listedThreads([thread("one", { dismissed_at })], new Map()).length;

  expect([dismissed(4), dismissed(5), dismissed(6)]).toEqual([1, 0, 0]);
});

test("the count takes the listed threads with an open attachment, and no thread that is only read", () => {
  const threads = [thread("one"), thread("two", { unresolved_attachments: 2 }), thread("read", { unresolved_attachments: 0 }),
    thread("gone", { dismissed_at: 9 })];

  expect(countOf(threads, held())).toBe(2);
  expect(countOf(threads, held(waiting("one", "a"), waiting("two", "b")))).toBe(1);
  expect(openCount(threads[1], held(waiting("two", "b")))).toBe(1);
});

test("a thread with a reminder is in neither the list nor the count, and is among the reminded unless it is answered or dismissed", () => {
  const reminder = { due_at: null };
  const threads = [thread("one"), thread("two", { reminder }), thread("gone", { reminder, dismissed_at: 9 })];
  const reminded = (...rows: ReturnType<typeof waiting>[]) => remindedThreads(threads, held(...rows)).map(({ id }) => id);

  expect(listedThreads(threads, held()).map(({ id }) => id)).toEqual(["one"]);
  expect(countOf(threads, held())).toBe(1);
  expect(reminded()).toEqual(["two"]);
  expect(reminded(waiting("two", "b"))).toEqual([]);
});

test("a reminder reads as its time today, its time tomorrow, or a change", () => {
  const now = new Date(2026, 11, 29, 14, 40).getTime();
  const due = (day: number, hour: number, minute: number) => ({ due_at: new Date(2026, 11, day, hour, minute).getTime() });

  expect(returnTime(due(29, 15, 40), now)).toBe("15:40");
  expect(returnTime(due(30, 9, 0), now)).toBe("Tomorrow 9:00");
  expect(returnTime(due(30, 0, 5), now)).toBe("Tomorrow 0:05");
  expect(returnTime({ due_at: null }, now)).toBe("When something changes");
});

test("an answer past its undo time is held until the board shows its verdict, and one undone before it is not", () => {
  const before = held(waiting("one", "a"));

  expect([...holdAnswers(before, [], 99, never).keys()]).toEqual([]);
  expect([...holdAnswers(before, [], 100, never).keys()]).toEqual(["a"]);
  expect([...holdAnswers(before, [], 100, () => true).keys()]).toEqual([]);
  expect([...holdAnswers(before, [waiting("one", "a", { state: "not_applied" })], 100, never).keys()]).toEqual([]);
});

test("a thread has changed when a later read lists other attachments or activity, or no longer lists it", () => {
  const before = thread("one");

  expect(hasChanged(before, [thread("one")])).toBe(false);
  expect(hasChanged(before, [thread("one", { unresolved_attachments: 0 })])).toBe(true);
  expect(hasChanged(before, [])).toBe(true);
});

test("the next item replaces one that leaves, or the one ahead when it was last", () => {
  const before = ["a", "b", "c", "d"];

  expect(replacementOf("b", before, ["a", "c", "d"])).toBe("c");
  expect(replacementOf("b", before, ["a", "d"])).toBe("d");
  expect(replacementOf("d", before, ["a", "b"])).toBe("b");
  expect(replacementOf("a", before, [])).toBe(null);
  expect(replacementOf(null, [], ["a"])).toBe(null);
});

test("each kind of attachment offers its answers, and only a spec asks why it is refused", () => {
  const labels = (attachment: object) => choicesOf(attachment).map(({ label, main }) => (main ? `*${label}` : label));
  const refusals = ["file_request", "spec_draft"].map((kind) => Boolean(choicesOf({ kind })[1].asksReason));

  expect(labels({ kind: "file_request" })).toEqual(["*Approve", "Refuse"]);
  expect(labels({ kind: "note" })).toEqual(["*Acknowledge"]);
  expect(labels({ kind: "poll", options: ["Forks", "Clones"], recommendation: "Clones" })).toEqual(["Forks", "*Clones"]);
  expect(choicesOf({ kind: "poll", options: ["Forks", "Clones"] })[0].answer).toEqual({ verdict: "choice", choice: "Forks" });
  expect(refusals).toEqual([false, true]);
});

test("an attachment is open without a verdict and without an answer that waits", () => {
  const info = { attachments: [{ id: "a", verdict: null }, { id: "b", verdict: {} }, { id: "c", verdict: null }] };

  expect(openAttachments(info, held(waiting("one", "c"))).map(({ id }) => id)).toEqual(["a"]);
  expect(openAttachments(null, held())).toEqual([]);
});

test("ages count minutes, then hours, then days, and never less than none", () => {
  const minutes = (count: number) => ageOf(0, count * 60_000);

  expect([0, 59, 60, 1439, 1440, 4320].map(minutes)).toEqual(["0 min", "59 min", "1 h", "23 h", "1 d", "3 d"]);
  expect(ageOf(10, 0)).toBe("0 min");
});

test("each author has a name, and every other role is egregore", () => {
  expect(["operator", "servitor", "aeon", "archon", "swarm", "system"].map(nameOf))
    .toEqual(["You", "Agent", "Aeon", "Archon", "egregore", "egregore"]);
});

test("a thread is about its parent, or the issue of its spec", () => {
  const spec = { attachments: [{ kind: "spec_draft", repo: "acme/app", issue: "#7" }] };

  expect(subjectOf(thread("one", { parent_ref: "acme/app#4" }), null)).toEqual({ project: "acme/app", issue: "#4", kind: null });
  for (const kind of ["issue", "pull_request"])
    expect(subjectOf(thread("one", { parent_ref: "acme/app#4", parent_kind: kind }), null)).toEqual({ project: "acme/app", issue: "#4", kind });
  expect(subjectOf(thread("one"), spec)).toEqual({ project: "acme/app", issue: "#7", kind: "issue" });
  expect(subjectOf(thread("one", { parent_ref: "release" }), null)).toBe(null);
});

test("only issues of the thread's project with a page become links, and none in code or in another link", () => {
  const issues = [
    { project: "acme/app", issue: "#4", url: "https://x/4" }, { project: "acme/app", issue: "#5", url: null },
    { project: "acme/other", issue: "#6", url: "https://y/6" },
  ];
  const linked = (text: string) => linkIssues(text, issuePages(issues).get("acme/app"));

  expect(linked("#4, (#4) and #5, #6, #44")).toBe("[#4](https://x/4), ([#4](https://x/4)) and #5, #6, #44");
  for (const text of ["`#4`", "``a ` #4``", "```\n#4\n```", "~~~sh\n#4\n~~~", "```\n#4", "[#4](https://z)", "https://z/#4", "a#4"])
    expect(linked(text)).toBe(text);
  expect(linked("```\n#4\n```\n#4")).toBe("```\n#4\n```\n[#4](https://x/4)");
  expect(issuePages(issues).has(undefined)).toBe(false);
});

test("a thread about an issue links it, and any other thread only when no pull request can have its number", () => {
  // Setup
  const pages = issuePages([{ project: "acme/app", issue: "#7", url: "https://x/7" }]);
  const spec = { attachments: [{ kind: "spec_draft", repo: "acme/app", issue: "#7" }] };
  const linked = (more: object, uniquePages: typeof pages, info: object | null = null) =>
    ["factory", "aeon", "servitor"].map((author_role) =>
      pagesFor(subjectOf(thread("one", { author_role, parent_ref: "acme/app#7", ...more }), info), pages, uniquePages).has("#7"));
  const [all, none] = [[true, true, true], [false, false, false]];

  // Execute and assert
  for (const [parent_kind, whenUnique, whenShared] of [["issue", all, all], ["pull_request", all, none], [null, all, none]] as const) {
    expect(linked({ parent_kind }, pages), `${parent_kind}`).toEqual(whenUnique);
    expect(linked({ parent_kind }, new Map()), `${parent_kind}`).toEqual(whenShared);
  }
  expect(linked({ parent_kind: null }, new Map(), spec)).toEqual(all);
  expect(linked({ parent_kind: "issue", parent_ref: "acme/other#7" }, pages)).toEqual(none);
  expect(linked({ parent_kind: null, parent_ref: null }, pages)).toEqual(none);
});

test("a title becomes Markdown only for a link, with its own marks kept as text", () => {
  const pages = new Map([["#4", "https://x/4"]]);

  expect(linkTitle("Fix a*b in #5", pages)).toBe(null);
  expect(linkTitle("Fix a*b in #4", pages)).toBe("Fix a\\*b in [#4](https://x/4)");
});

test("a spec that a thread's body repeats is left out of the body, and any other body stays whole", () => {
  const info = (text: string | null) => ({ attachments: [{ kind: "spec_draft", text }] });

  expect(bodyOf({ body: "Why it changed\n\n# Spec\n\nDo it.\n" }, info("# Spec\n\nDo it."))).toBe("Why it changed");
  for (const other of [null, info(null), info("# Another spec"), { attachments: [{ kind: "note", text: "Do it." }] }])
    expect(bodyOf({ body: "Why it changed\n\nDo it." }, other)).toBe("Why it changed\n\nDo it.");
});

test("a diff keeps every line, in runs of one kind", () => {
  const lines = ["@@ line 3", "-old", "+new", "+more", "@@ line 9", "+last"];
  const runs = diffRuns(lines);

  expect(runs.map(({ kind }) => kind).join("")).toBe("@-+@+");
  expect(runs.flatMap(({ lines }) => lines)).toEqual(lines);
});

test("a requested file with no changed line says what approving it does", () => {
  expect(diffNote(null)).toContain("approving writes nothing");
  expect(diffNote([])).toContain("create an empty file");
  expect(diffNote(["@@ line 1", "+new"])).toBe(null);
});

function recorded() {
  const sent: string[][] = [];
  const engagement = new Engagement((events: { thread: string; kind: string }[]) => {
    sent.push(events.map(({ thread, kind }) => `${thread} ${kind}`));
  });
  return { sent, engagement };
}

test("impressions and skips go out together every 3 seconds, and each thread is seen once", () => {
  const { sent, engagement } = recorded();
  const [one, two] = [thread("one"), thread("two")];

  engagement.show([one, two], one, 1000);
  engagement.sendDue(3000);
  engagement.show([one, two], one, 1500);
  engagement.step();
  engagement.show([one, two], two, 1600);
  engagement.sendDue(5900);
  engagement.sendDue(6000);

  expect(sent).toEqual([["one feed_impression", "two feed_impression"], ["one scroll_skip"]]);
});

test("an item opens after 2 seconds, once, and again on new activity, and is no skip then", () => {
  const { sent, engagement } = recorded();
  const one = thread("one"), later = thread("one", { last_activity_at: 9 });
  const opened = () => sent.flat().filter((event) => event.endsWith("thread_opened")).length;

  engagement.show([], one, 1000);
  engagement.show([], one, 2999);
  expect(opened()).toBe(0);
  engagement.show([], one, 3000);
  engagement.open(one);
  expect(opened()).toBe(1);
  engagement.show([], later, 3100);
  engagement.step();
  engagement.send(3200);
  expect(sent.flat()).toEqual(["one thread_opened", "one thread_opened"]);
});

test("a hidden page starts the time over and records no skip for it", () => {
  const { sent, engagement } = recorded();

  engagement.show([], thread("one"), 1000);
  engagement.hide();
  engagement.step();
  engagement.show([], thread("one"), 4000);
  engagement.send(5000);

  expect(sent).toEqual([]);
});

const names = [
  { name: "aeon", kind: "aeon", about: "Watches every agent", project: null },
  { name: "issue-12", kind: "agent", about: "Store the tags", project: "acme/web" },
  { name: "issue-12", kind: "agent", about: "Update oneironautics", project: "acme/app" },
  { name: "fuzzing", kind: "archon", about: "No prompt yet", project: null },
];

test("the list opens for an @ at the start of a word, with what is typed up to the caret", () => {
  expect(["@", "ask @oneir", "a\n@pr-7"].map((text) => typedAt(text, text.length))).toEqual(["", "oneir", "pr-7"]);
  expect(typedAt("ask @oneir", 7)).toBe("on");
  expect(["ask", "ops@example", "@aeon ", "@a.b"].map((text) => typedAt(text, text.length))).toEqual([null, null, null, null]);
});

test("the list finds a name by what it is about, and shows the agent of the thread's project when two share a name", () => {
  const listed = (typed: string, project: string | null) => matching(names, typed, project).map(({ about }) => about);

  expect(listed("", "acme/app")).toEqual(["Watches every agent", "Update oneironautics", "No prompt yet"]);
  expect(listed("ISSUE", null)).toEqual(["Store the tags"]);
  expect(listed("oneir", "acme/app")).toEqual(["Update oneironautics"]);
  expect(listed("nobody", null)).toEqual([]);
});

test("a whole name is picked before a longer one, and none is picked for work that is not listed", () => {
  const agents = ["issue-52", "issue-5", "pr-12"].map((name) => ({ name, kind: "agent", about: "On issue-5", project: null }));
  const picked = (typed: string) => {
    const rows = matching(agents, typed, null);
    return rows[firstPick(rows, typed)]?.name;
  };

  expect(["issue-5", "issue-52", "issue-", "pr-1", "5"].map(picked)).toEqual(["issue-5", "issue-52", "issue-52", undefined, "issue-52"]);
});

test("a thread's project is that of its issue, or else the one whose board holds it", () => {
  const on = (board: string) => ({ ...thread("one"), board });

  expect(projectOf(on("acme-app"), { project: "acme/web", issue: "#3" }, names)).toBe("acme/web");
  expect(projectOf(on("acme-app"), null, names)).toBe("acme/app");
  expect(projectOf(on("general"), null, names)).toBeNull();
});

test("a chosen name replaces what is typed and leaves one space before the rest", () => {
  expect(withName("ask @oneir", 10, "issue-12")).toEqual({ text: "ask @issue-12 ", caret: 14 });
  expect(withName("ask @on  about it", 7, "aeon")).toEqual({ text: "ask @aeon about it", caret: 10 });
  expect(withName("@issue-528 go on", 8, "issue-528")).toEqual({ text: "@issue-528 go on", caret: 11 });
});

test("a mention of an agent is marked where the drawn Markdown has it, and other names, code, and links are not", () => {
  const marked = (text: string) => {
    const { text: drawn, ranges } = markMentions(text, names);
    return { drawn, marks: ranges.map(({ start, end }) => drawn.slice(start, end)) };
  };

  expect(marked("@aeon and (@issue-OPS-7), @fuzzing: see **@pr-7**")).toEqual({
    drawn: "__@aeon__ and (__@issue-OPS-7__), __@fuzzing__: see **__@pr-7__**",
    marks: ["__@aeon__", "__@issue-OPS-7__", "__@fuzzing__", "__@pr-7__"],
  });
  for (const plain of ["@release", "ops@aeon", "`@aeon`", "```\n@aeon\n```", "[@aeon](https://a.example)", "@issue-", "@aeon-2"]) {
    expect(marked(plain)).toEqual({ drawn: plain, marks: [] });
  }
});
