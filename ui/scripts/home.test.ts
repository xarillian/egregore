import { expect, test } from "bun:test";
import { isWaitingForOperator } from "../defaults/mods/config/waiting.js";
import { listedThreads, subjectOf } from "../defaults/mods/inbox/items.js";
import { load } from "./test-support";

const { placeOf, STEPS } = await load("item", "work.js", "({ placeOf, STEPS })", { isWaitingForOperator, listedThreads, subjectOf });
const {
  emptyText, firstParagraph, inQueue, listedIssues, needsOperator, SORTS, TABS, viewFrom,
} = await load("home", "queue.js",
  "({ emptyText, firstParagraph, inQueue, listedIssues, needsOperator, SORTS, TABS, viewFrom })", { isWaitingForOperator, placeOf });
const { keyWriter, projectNames } = await load("home", "keys.js", "({ keyWriter, projectNames })");
const { pathOf, placed, queueGraph, titleLines } =
  await load("home", "blockers.js", "({ pathOf, placed, queueGraph, titleLines })", { inQueue });

const APP = "acme/app", WEB = "acme/web";
const page = (project: string, number: number) => `https://example.com/${project}/${number}`;
const issue = (number: number, more = {}) => ({
  id: `${APP}#${number}`, project: APP, issue: `#${number}`, title: `Issue ${number}`, priority: null, step: "queued",
  conditions: [] as any[], url: page(APP, number) as string | null, labels: [] as string[], ...more,
});
const operator = [{ name: "question", reason: "question q-1", waits_on: "operator" }];
const agent = [{ name: "implementing", reason: "implementing", waits_on: "agent" }];
const view = (more = {}) => ({ tab: "all", sort: "priority", find: "", ...more });
const numbers = (issues: any[], more = {}) => listedIssues(issues, view(more)).map(({ issue }: any) => Number(issue.slice(1)));

const QUEUE = [
  issue(4, { step: "implementation", conditions: agent }),
  issue(9),
  issue(2, { step: "pull_request", conditions: operator }),
  issue(7, { step: "spec_review", conditions: operator }),
  issue(5, { step: "merged", conditions: operator }),
];

test("each tab lists the issues of its steps, and Needs you lists those that wait on the operator before they merge", () => {
  const listed = Object.fromEntries(TABS.map(({ id }: any) => [id, numbers(QUEUE, { tab: id })]));

  expect(listed).toEqual({ all: [4, 9, 2, 7], operator: [2, 7], queued: [9], running: [4, 7], review: [2], merged: [5] });
});

test("an issue that the operator paused does not need them", () => {
  // Setup
  const paused = issue(4, { conditions: [{ name: "paused_by_operator", reason: "you paused it", waits_on: "operator" }] });
  const asking = issue(5, { conditions: [...paused.conditions, ...operator] });

  // Execute and assert
  expect([paused, asking].map(needsOperator)).toEqual([false, true]);
});

test("an issue at any step is under exactly one of Queued, Running, In review, and Merged", () => {
  const stages = ["queued", "running", "review", "merged"];
  for (const { step } of STEPS) {
    const under = stages.filter((tab) => numbers([issue(1, { step })], { tab }).length);
    expect(under.length, step).toBe(1);
  }
});

test("a sort puts the issues in its order, and Priority keeps the order in which egregore takes them", () => {
  const sorted = Object.fromEntries(SORTS.map(({ id }: any) => [id, numbers(QUEUE, { sort: id })]));

  expect(sorted).toEqual({ active: [2, 7, 4, 9], priority: [4, 9, 2, 7], newest: [9, 7, 4, 2], oldest: [2, 4, 7, 9] });
});

test("a sort by number or activity does not depend on the order of the issues, and equal issues keep theirs", () => {
  const others = [QUEUE.toReversed(), [...QUEUE.slice(2), ...QUEUE.slice(0, 2)]];
  const twins = [issue(3, { id: "b", project: WEB }), issue(3, { id: "a" })];

  for (const sort of ["active", "newest", "oldest"]) {
    for (const other of others) expect(numbers(other, { sort }), sort).toEqual(numbers(QUEUE, { sort }));
    expect(listedIssues(twins, view({ sort })).map(({ id }: any) => id), sort).toEqual(["b", "a"]);
  }
});

test("Find matches a title, a key, a project, and a label, whatever their case", () => {
  const issues = [issue(12, { title: "Draw the Graph" }), issue(30, { labels: ["area: UI"] }), issue(41, { project: WEB, title: null })];

  for (const [find, found] of [["graph", [12]], ["#30", [30]], ["AREA: ui", [30]], ["acme/web", [41]], ["web#41", [41]], [" ", [12, 30, 41]], ["none", []]] as [string, number[]][]) {
    expect(numbers(issues, { find }), find).toEqual(found);
  }
  const linear = issue(7, { project: WEB, issue: "OPS-7" });
  expect(listedIssues([issue(12), linear], view({ find: "web OPS-7" }))).toEqual([linear]);
});

test("an empty list says what is empty", () => {
  expect(emptyText({ tab: "all", find: " x " })).toBe('Nothing in the queue matches "x".');
  expect(emptyText({ tab: "all", find: "" })).toBe("The queue is empty here. Add an issue or widen the filter.");
  expect(emptyText({ tab: "merged", find: " " })).toBe("Nothing here.");
});

test("each project has its short name, and two of the same name have their owners too", () => {
  const names = projectNames([issue(1), issue(3), issue(4, { project: "labs/app" }), issue(2, { project: WEB })]);

  expect([...names]).toEqual([[APP, APP], ["labs/app", "labs/app"], [WEB, "web"]]);
});

test("a key names its project only where the queue shows several", () => {
  const web = issue(2, { project: WEB });
  const linear = { project: WEB, issue: "OPS-7" };

  expect([issue(1), web, linear].map(keyWriter(projectNames([issue(1), web])))).toEqual(["app#1", "web#2", "web OPS-7"]);
  expect([web, linear].map(keyWriter(projectNames([web])))).toEqual(["#2", "OPS-7"]);
  expect([issue(1), web].map(keyWriter(projectNames([issue(1)])))).toEqual(["#1", "web#2"]);
});

test("a remembered view that is missing, broken, or from another version starts over where it is unknown", () => {
  const start = viewFrom(null);

  expect(start).toEqual({ tab: "all", sort: "active", find: "", labels: false, number: true });
  expect(viewFrom("{")).toEqual(start);
  expect(viewFrom('{"tab":"gone","sort":"oldest","labels":true}')).toEqual({ ...start, sort: "oldest", labels: true });
});

const edge = (from: string, to: string) => ({ from, to });
// The issues that each issue leads to over `edges`.
function leadsTo(ids: string[], edges: { from: string; to: string }[]) {
  const reached = new Map(ids.map((id) => [id, new Set(edges.filter(({ from }) => from === id).map(({ to }) => to))]));
  for (const by of ids) for (const from of ids) if (reached.get(from)!.has(by)) for (const to of reached.get(by)!) reached.get(from)!.add(to);
  return new Map(ids.map((id) => [id, [...reached.get(id)!].sort()]));
}

test("for every set of edges among four issues, each issue has its own place and the drawn edges lead as far", () => {
  const ids = ["a", "b", "c", "d"];
  const possible = ids.flatMap((from) => ids.filter((to) => to !== from).map((to) => edge(from, to)));
  let checked = 0;
  for (let set = 0; set < 2 ** possible.length; set++) {
    const edges = possible.filter((_, at) => set & (1 << at));
    const { places, edges: drawn } = placed(edges);
    const spots = [...places.values()].map(({ column, row }: any) => `${column} ${row}`);
    const reached = leadsTo(ids, edges);
    const hasCycle = ids.some((id) => reached.get(id)!.includes(id));

    if (new Set(spots).size !== spots.length) throw new Error(`two issues share a place: ${JSON.stringify(edges)}`);
    if (JSON.stringify([...leadsTo(ids, drawn)]) !== JSON.stringify([...reached])) throw new Error(`an edge is lost: ${JSON.stringify(edges)}`);
    if (!hasCycle && edges.some(({ from, to }) => places.get(from).column >= places.get(to).column)) throw new Error(`a blocker is not on the left: ${JSON.stringify(edges)}`);
    if (edges.some((edge) => reached.get(edge.from)!.includes(edge.from) && !drawn.includes(edge))) throw new Error(`an edge at a cycle is lost: ${JSON.stringify(edges)}`);
    checked++;
  }
  expect(checked).toBe(4096);
});

test("an edge that a longer path implies is not drawn, and a blocker is just left of what it blocks", () => {
  const { places, edges } = placed([edge("a", "b"), edge("b", "c"), edge("a", "c"), edge("d", "c")]);

  expect(edges).toEqual([edge("a", "b"), edge("b", "c"), edge("d", "c")]);
  expect(Object.fromEntries(places)).toEqual({ a: { column: 0, row: 0 }, b: { column: 1, row: 0 }, c: { column: 2, row: 0 }, d: { column: 1, row: 1 } });
});

const node = (key: string, more = {}) =>
  ({ key, title: `Node ${key}`, progress: "not_started", outside: false, url: page(APP, Number(key.split("#")[1])), ...more });
const graphOf = (project: string, issues: any[], edges: { from: string; to: string }[]) => ({ project, issues, edges });
const states = (graph: any) => Object.fromEntries(graph.boxes.map(({ key, state }: any) => [key, state]));

test("the graph has the blockers of the queue and their own blockers, with the state of each", () => {
  // Setup
  const issues = [issue(1), issue(8), issue(9, { step: "merged" })];
  const graph = graphOf(APP, ["#1", "#2", "#3", "#4", "#8", "#9"].map((key) => node(key, key === "#3" ? { progress: "finished" } : {})),
    [edge("#2", "#1"), edge("#3", "#2"), edge("#4", "#3"), edge("#9", "#1")]);

  // Execute
  const drawn = queueGraph(issues, [graph]);

  // Assert
  expect(states(drawn)).toEqual({ "#1": "queued", "#2": "other", "#3": "finished", "#9": "finished" });
  expect(drawn.loose.map(({ issue }: any) => issue)).toEqual(["#8"]);
});

test("a blocker of another project is in the queue when work lists it, and is one issue in both graphs", () => {
  // Setup
  const web = issue(5, { id: `${WEB}#5`, project: WEB, url: page(WEB, 5) });
  const app = (url: string | null) => graphOf(APP, [node("#1"), node(`${WEB}#5`, { outside: true, url })], [edge(`${WEB}#5`, "#1")]);
  const own = graphOf(WEB, [node("#5", { url: page(WEB, 5) }), node("#6", { url: null })], [edge("#6", "#5")]);

  // Execute and assert
  for (const url of [page(WEB, 5), null]) {
    const both = queueGraph([issue(1), web], [app(url), own]);
    expect(states(both)).toEqual({ "#1": "queued", "#5": "queued", "#6": "other" });
    const unread = queueGraph([issue(1), web], [app(url)]);
    expect(unread.boxes.find(({ key }: any) => key === "#5").issue).toBe(web);
    expect(unread.loose).toEqual([]);
  }
  expect(states(queueGraph([issue(1)], [app(page(WEB, 5))]))).toEqual({ "#1": "queued", [`${WEB}#5`]: "other" });
});

test("an issue that its graph does not have has no dependencies, and one whose graph is not read is not listed as such", () => {
  expect(queueGraph([issue(1)], [graphOf(APP, [], [])])).toEqual({ boxes: [], edges: [], loose: [issue(1)] });
  expect(queueGraph([issue(1)], [])).toEqual({ boxes: [], edges: [], loose: [] });
});

test("the path of an issue has all that it waits on and all that waits on it, and ends in a cycle", () => {
  const edges = [edge("a", "b"), edge("b", "c"), edge("d", "c"), edge("x", "y"), edge("y", "x")];
  const path = (id: string) => {
    const { boxes, edges: lit } = pathOf(edges, id);
    return [[...boxes].sort().join(""), lit.size];
  };

  expect([path("a"), path("b"), path("c"), path("x")]).toEqual([["abc", 2], ["abc", 2], ["abcd", 3], ["xy", 2]]);
});

test("a title is cut to two lines between words", () => {
  expect(titleLines("Draw the graph")).toEqual(["Draw the graph"]);
  expect(titleLines("Serve every agent's local decisions from one shared Chorus host")).toEqual(["Serve every agent's local", "decisions from one shared Chor…"]);
  expect(titleLines("x".repeat(40))).toEqual(["x".repeat(31), "x".repeat(9)]);
});

test("the first item says its first paragraph, or else what it asks", () => {
  const request = { kind: "file_request", files: [{ path: "a", reason: "Run it faster" }] };
  const said = (body: string, attachment?: any) => firstParagraph("Title", body, attachment);

  expect(said("# Title\n\nOne\ntwo\n\nthree", request)).toBe("One\ntwo");
  expect(said("## Title\nOne\n\ntwo", request)).toBe("One");
  expect(said("#953 needs more tests.\n\nDetails follow.", request)).toBe("#953 needs more tests.");
  expect(said("", request)).toBe("Run it faster");
  expect(said("", { kind: "note", text: "Found nothing" })).toBe("Found nothing");
  expect(said("", { kind: "spec_draft", text: "# Spec" })).toBe("");
  expect(said("")).toBe("");
});

test("the first item says the question that its buttons answer, unless the title is that question", () => {
  const poll = { kind: "poll", question: "May an agent recreate it?" };

  expect(firstParagraph("Guarded files", "Main deleted one.", poll)).toBe(poll.question);
  expect(firstParagraph(poll.question, "Main deleted one.", poll)).toBe("Main deleted one.");
  expect(firstParagraph(poll.question, "", poll)).toBe("");
});

test("a code block with an empty line in it is one paragraph", () => {
  for (const fence of ["```", "~~~~"]) {
    const code = `${fence}rust\nlet a = 1;\n\nlet b = 2;\n${fence}`;
    expect(firstParagraph("Title", `# Heading\n\n${code}\n\nAfter it.`, undefined)).toBe(code);
  }
});
