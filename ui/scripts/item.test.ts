import { expect, test } from "bun:test";
import { isWaitingForOperator } from "../defaults/mods/config/waiting.js";
import { listedThreads, subjectOf } from "../defaults/mods/inbox/items.js";
import { load } from "./test-support";

const {
  actorOf, agentOf, answerableWork, approverOf, conditionText, firstCondition, holdShown, lastAgentOf, mainAct, moreActs,
  nameIn, needsOf, pickMark, placeOf, specAndQuestions, STEPS, viewShown, viewsOf,
} = await load("item", "work.js",
  "({ actorOf, agentOf, answerableWork, approverOf, conditionText, firstCondition, holdShown, lastAgentOf, mainAct, moreActs, nameIn, needsOf, pickMark, placeOf, specAndQuestions, STEPS, viewShown, viewsOf })",
  { isWaitingForOperator, listedThreads, subjectOf });
const { historyOf, sentenceOf } = await load("item", "history.js", "({ historyOf, sentenceOf })", { actorOf, nameIn, placeOf, STEPS });

const HOUR = 3_600_000;
const ORDER = ["queued", "spec", "spec_review", "implementation", "pull_request", "merged"];

const item = (more = {}) => ({
  id: "acme/app#4", project: "acme/app", issue: "#4", unique_key: true, title: "An issue", step: "queued", conditions: [] as any[],
  pull_request: null as any, agents: [] as any[], spec: null as any, questions: [] as any[], history: [] as any[], steps: [] as any[], ...more,
});
const thread = (id: string, more = {}) => ({
  id, author_role: "servitor", parent_ref: "acme/app#4", parent_kind: "issue", unresolved_attachments: 1, dismissed_at: null, last_activity_at: 5, ...more,
});
const draft = { id: "draft", kind: "spec_draft", repo: "acme/app", issue: "#4", verdict: null };
const none = { spec: null, questions: [] };
const waits = { spec: null, questions: [thread("one")] };
const names = (views: any[]) => views.map(({ name, waits }) => (waits ? `${name}!` : name));
const change = (subject: string, field: string, value: string | null, reason: string | null = null, at = 1) =>
  ({ id: 1, at, subject, field, old: null, new: value, reason });
const moved = (step: string, at: number, waited_on: string | null = null) => ({ step, at, waited_on });

test("the tabs follow the step and what waits, and the page shows what waits first", () => {
  const spec = { revision: 1 };
  const held = [{ name: "held_by_review_triage", waits_on: "operator", reason: "too large" }];
  for (const [step, more, needs, tabs, shown] of [
    ["queued", {}, none, [], null],
    ["queued", {}, waits, ["Question!"], "question"],
    ["spec", {}, none, ["Session"], "session"],
    ["spec_review", { spec }, none, ["Session", "Spec"], "spec"],
    ["spec_review", { spec }, { spec: thread("draft"), questions: [] }, ["Session", "Spec!"], "spec"],
    ["spec_review", { spec }, { spec: thread("draft"), questions: [thread("one")] }, ["Question!", "Session", "Spec!"], "question"],
    ["implementation", { spec }, none, ["Session", "Spec"], "session"],
    ["implementation", { spec }, { spec: null, questions: [thread("one"), thread("two")] }, ["2 questions!", "Session", "Spec"], "question"],
    ["pull_request", { conditions: held }, none, ["Review!", "Session"], "review"],
    ["pull_request", { conditions: held }, waits, ["Question!", "Session"], "question"],
    ["merged", { spec }, none, ["Session", "Spec"], "session"],
  ] as [string, object, any, string[], string | null][]) {
    const views = viewsOf(item({ step, ...more }), needs);
    expect(names(views), step).toEqual(tabs);
    expect(viewShown(views, step, null, ""), step).toBe(shown);
  }
});

const acting = (actions: string[], ...conditions: string[]) => item({ actions, conditions: conditions.map((name) => ({ name })) });

test("the first button resumes, starts, or pauses, whichever the daemon takes", () => {
  const labels = [["resume", "hold"], ["start", "hold"], ["pause", "hold"], ["hold"]].map((actions) => mainAct(acting(actions))?.label);

  expect(labels).toEqual(["Resume", "Start now", "Pause", undefined]);
});

test("the hold has no button while the issue asks the operator for another answer", () => {
  expect(holdShown(acting(["hold"]))).toEqual({ action: "hold", isOn: false });
  expect(holdShown(acting(["release"]))).toEqual({ action: "release", isOn: true });
  expect(holdShown(acting(["pause"]))).toBeNull();
  for (const name of ["under_specified", "held_by_review_triage", "held_by_operator"]) expect(holdShown(acting(["release"], name)), name).toBeNull();
});

test("the More menu starts an issue in four ways, and removes it", () => {
  const offered = (actions: string[]) => moreActs(acting(actions)).map(({ name, options }: any) => [name, options?.skip]);
  const remove = ["Remove from the queue", undefined];

  expect(offered(["start", "removeFromQueue"])).toEqual([
    ["Start now", undefined], ["Start, skip triage", ["triage"]], ["Start, skip slots", ["slots"]],
    ["Start, skip both", ["triage", "slots"]], remove,
  ]);
  expect(offered(["hold", "removeFromQueue"])).toEqual([remove]);
  expect(offered(["pause", "hold"])).toEqual([]);
});

test("the More menu takes the own hold off while the hold has no button", () => {
  const offered = (...held: string[]) => moreActs(acting(["release"], ...held)).map(({ name, action }: any) => [name, action]);
  const release = [["Remove the hold", "release"]];

  expect([offered(), offered("held_by_operator"), offered("held_by_review_triage")]).toEqual([[], release, release]);
});

test("the page answers the work of its issue, whatever holds the pull request", () => {
  // Setup
  const under = { id: "issue:4", kind: "under_specified_issue", hold: null, issue: "acme/app#4" };
  const own = { id: "pr:9", kind: "held_pull_request", hold: "operator", issue: "acme/app#4" };
  const triaged = { ...own, hold: "review_triage" };
  const updated = { ...own, hold: "awaits_reapproval" };

  // Execute and assert
  expect([[under], [own], [triaged], [updated], [{ ...under, issue: "acme/app#5" }]].map((work) => answerableWork(work, "acme/app#4")))
    .toEqual([under, own, triaged, updated, null]);
  expect(names(viewsOf(item(), none, under))).toEqual(["Question!"]);
  expect(names(viewsOf(item({ step: "pull_request" }), none, own))).toEqual(["Review!", "Session"]);
  expect(names(viewsOf(item(), waits, under))).toEqual(["Question!"]);
});

test("a picked tab stays until the issue moves on or another thread waits first", () => {
  // Setup
  const working = item({ step: "implementation", spec: { revision: 1 } });
  const views = viewsOf(working, none);
  const picked = { view: "spec", mark: pickMark(working, []) };
  const shown = (now: ReturnType<typeof item>, needs: any[]) => viewShown(views, now.step, picked, pickMark(now, needs));

  // Execute and assert
  expect(shown(working, [])).toBe("spec");
  expect(shown({ ...working, step: "pull_request" }, [])).toBe("session");
  expect(shown(working, [thread("one")])).toBe("session");
  expect(viewShown(viewsOf(item({ step: "implementation" }), none), "implementation", picked, picked.mark)).toBe("session");
});

test("the session is that of the agent that fits the step, else of the last one", () => {
  const agents = [{ name: "a", stage: "spec" }, { name: "b", stage: "implement" }, { name: "c", stage: "repair" }, { name: "d", stage: null }];
  const nameAt = (step: string, live = agents) => agentOf({ step, agents: live })?.name;

  expect(ORDER.map((step) => nameAt(step))).toEqual(["d", "a", "a", "b", "c", "d"]);
  expect(nameAt("pull_request", agents.slice(0, 2))).toBe("b");
  expect(agentOf({ step: "spec", agents: [] })).toBe(null);
  expect(lastAgentOf([change("#4/scribe", "spec", "live"), change("PR 7/reader", "repair", "live"), change("PR 7", "CI", "passed")])).toBe("reader");
  expect(lastAgentOf([change("#4", "spec", "submitted")])).toBe(null);
});

test("a thread is about its issue, about a question of its agents, or about its pull request", () => {
  // Setup
  const infos: Record<string, any> = { draft: { attachments: [draft] }, sent: { attachments: [draft] } };
  const threads = [
    thread("own"),
    thread("other", { parent_ref: "acme/app#5" }),
    thread("elsewhere", { parent_ref: "acme/web#4" }),
    thread("asked", { parent_ref: null }),
    thread("answered", { parent_ref: null }),
    thread("draft", { parent_ref: null }),
    thread("sent", { author_role: "factory", parent_ref: null }),
    thread("pull-7", { author_role: "factory", parent_ref: "acme/app#7", parent_kind: "pull_request" }),
    thread("pull-7-by-aeon", { author_role: "aeon", parent_ref: "acme/app#7", parent_kind: "pull_request" }),
    thread("pull-4", { author_role: "aeon", parent_kind: "pull_request" }),
    thread("start", { author_role: "factory" }),
    thread("issue-7", { author_role: "factory", parent_ref: "acme/app#7" }),
    thread("issue-7-by-aeon", { author_role: "aeon", parent_ref: "acme/app#7" }),
    thread("dismissed", { dismissed_at: 9 }),
    thread("reminded", { reminder: { due_at: null } }),
    thread("held"),
  ];
  const questions = [{ thread: "asked", answer: null }, { thread: "answered", answer: { by: "aeon" } }];
  const held = new Map([["held-1", { thread: "held" }]]);
  const needs = (of: object) => needsOf(item({ questions, ...of }), threads, held, (id: string) => infos[id] ?? null).map(({ id }: any) => id);

  // Execute and assert
  expect(needs({ pull_request: { number: 7 } })).toEqual(["own", "asked", "draft", "sent", "pull-7", "pull-7-by-aeon", "start"]);
  expect(needs({})).toEqual(["own", "asked", "draft", "sent", "start"]);
  expect(needs({ issue: "#7", questions: [], pull_request: { number: 9 } })).toEqual(["issue-7", "issue-7-by-aeon"]);
  expect(needsOf(
    item({ project: "acme/APP", issue: "OPS-7", questions: [] }),
    [thread("lin-own", { parent_ref: "acme/APPOPS-7", parent_kind: "issue" }), thread("lin-other", { parent_ref: "acme/APPOPS-8", parent_kind: "issue" })],
    new Map(),
    () => null,
  ).map(({ id }: any) => id)).toEqual(["lin-own"]);
});

test("a thread of unknown kind is about its issue or pull request only when they cannot share a number, unless it has the spec", () => {
  // Setup
  const unknown = { parent_kind: null };
  const threads = [thread("four", unknown), thread("seven", { ...unknown, parent_ref: "acme/app#7" }), thread("old-spec", unknown)];
  const infoOf = (id: string) => (id === "old-spec" ? { attachments: [draft] } : { attachments: [] });
  const needs = (unique_key: boolean) =>
    needsOf(item({ unique_key, pull_request: { number: 7 } }), threads, new Map(), infoOf).map(({ id }: any) => id);

  // Execute and assert
  expect(needs(true)).toEqual(["four", "seven", "old-spec"]);
  expect(needs(false)).toEqual(["old-spec"]);
});

test("the spec that waits is apart from the questions until it has an answer", () => {
  const question = { thread: thread("one"), open: [] };
  const [asked, answered] = [[draft], []].map((open) => ({ thread: thread("draft"), open }));

  expect(specAndQuestions([question, asked])).toEqual({ spec: asked, questions: [question] });
  expect(specAndQuestions([question, answered])).toEqual({ spec: null, questions: [question, answered] });
  expect(specAndQuestions([question, answered], "draft").questions).toEqual([answered, question]);
});

test("only a thread that could be about the issue is read", () => {
  // Setup
  const threads = [thread("own"), thread("other", { parent_ref: "acme/app#5" }), thread("elsewhere", { parent_ref: "acme/web#4" }), thread("unnamed", { parent_ref: null })];
  const read: string[] = [];

  // Execute
  needsOf(item(), threads, new Map(), (id: string) => { read.push(id); return null; });

  // Assert
  expect(read).toEqual(["own", "unnamed"]);
});

test("the head names what waits for the operator, else the first condition", () => {
  const conditions = [{ waits_on: "agent", name: "a" }, { waits_on: "operator", name: "b" }];

  expect(firstCondition(conditions).name).toBe("b");
  const paused = { waits_on: "operator", name: "paused_by_operator" };
  expect([firstCondition([paused]).name, firstCondition([paused, conditions[1]]).name]).toEqual(["paused_by_operator", "b"]);
  expect(firstCondition(conditions.slice(0, 1)).name).toBe("a");
  expect(firstCondition([])).toBe(null);
  expect(conditionText({ name: "question", reason: "question q-1", waits_on: "operator" })).toBe("Waiting for you");
  expect(conditionText({ name: "question", reason: "question q-1", waits_on: "aeon" })).toBe("Waiting for the aeon");
  expect(conditionText({ name: "start_with_operator", reason: "asked in thr-7", waits_on: "operator" })).toBe("Waiting for you");
  expect(conditionText({ name: "stalled_with_operator", reason: "asked in thr-8", waits_on: "operator" })).toBe("Waiting for you");
  expect(conditionText({ name: "review_with_operator", reason: "asked in thr-9", waits_on: "operator" })).toBe("Waiting for you");
  expect(conditionText({ name: "reviewing_change", reason: "review 1 at abc", waits_on: "agent" })).toBe("In adversarial review");
  expect(conditionText({ name: "left_to_operator", reason: "the operator keeps it", waits_on: "operator" })).toBe("Left to you");
  // The page cannot show the thread of a file request, so its condition names it.
  expect(conditionText({ name: "file_request", reason: "file request thr-9: Pin an action", waits_on: "operator" })).toBe("File request thr-9: Pin an action");
  expect(conditionText({ name: "open_blockers", reason: "blocked by #3", waits_on: "egregore" })).toBe("Blocked by #3");
});

test("what the operator chose about an issue reads in a word or two", () => {
  const chosen = ["starting", "starts_on_play", "just_added", "paused_by_operator", "held_by_operator", "under_specified"];

  expect(chosen.map((name) => conditionText({ name, reason: "why", waits_on: "operator" })))
    .toEqual(["Starting", "Starts on Play", "Added", "Paused", "Held for you", "Under-specified"]);
  expect(conditionText({ name: "held_by_operator", reason: "why", waits_on: "egregore" })).toBe("Approving");
  expect(conditionText({ name: "open_blockers", reason: "blocked by #77", waits_on: "egregore" })).toBe("Blocked by #77");
});

test("only an approval names an approver, whatever step the issue is at", () => {
  const approver = (step: string, ruling: object | null) => approverOf(item({ step, spec: { revision: 1, ruling } }));

  expect(approver("implementation", { verdict: "approved", by: "aeon" })).toBe("aeon");
  expect(approver("implementation", { verdict: "approved", by: "someone" })).toBe("operator");
  expect(approver("pull_request", { verdict: "denied", by: "aeon" })).toBe(null);
  expect(approver("pull_request", null)).toBe(null);
  expect(approverOf(item({ step: "merged" }))).toBe(null);
});

test("each change reads as a sentence and names who did it", () => {
  for (const [subject, field, value, reason, who, sentence] of [
    ["#4/scribe", "spec", "live", "claude opus high", "agent", "scribe started"],
    ["PR 7/reader", "repair", "live", null, "agent", "reader started"],
    ["#4", "issue triage", "ready", null, "egregore", "Passed issue triage"],
    ["#4", "issue triage", "sent back", "no steps", "egregore", "Issue triage: sent back: no steps"],
    ["#4", "issue triage", "asked the operator in thr-7", "scope: 0.60", "egregore", "Asked you whether to start it: scope: 0.60"],
    ["#4", "issue triage", "asked the operator in thr-7", null, "egregore", "Asked you whether to start it"],
    ["#4", "spec", "submitted", "claim episode 1", "agent", "Submitted the spec"],
    ["#4", "spec", "sent back", "unclear", "agent", "Sent the issue back: unclear"],
    ["#4", "spec review", "with the operator", null, "egregore", "Put the spec on the board for you"],
    ["#4", "spec review", "approved", null, "operator", "Approved the spec"],
    ["#4", "spec review", "revised", null, "operator", "Approved the spec with changes"],
    ["#4", "spec review", "denied", "no tests", "operator", "Sent the spec back: no tests"],
    ["PR 7", "state", "open", null, "agent", "Opened the pull request"],
    ["PR 7", "state", "merged", null, "egregore", "Merged"],
    ["PR 7", "state", "closed", null, "egregore", "Closed the pull request"],
    ["PR 7", "CI", "passed", null, "egregore", "CI passed"],
    ["PR 7", "CI", "failed", "Test", "egregore", "CI failed: Test"],
    ["PR 7", "head", "abc", null, "agent", "Pushed a commit"],
    ["PR 7", "review triage", "passed", "small", "egregore", "Passed review triage"],
    ["PR 7", "review triage", "held", "too large", "egregore", "Review triage held it for you: too large"],
    ["PR 7", "review triage", "sent back", "diff (different)", "egregore", "Review triage sent it back to the agent: diff (different)"],
    ["PR 7", "lints", "put on the board", "a TODO", "egregore", "The lints held it for you: a TODO"],
    ["#4", "listing", "no longer listed", null, "egregore", "listing: no longer listed"],
    ["PR 7", "guarded files", "brought", "AGENTS.md", "egregore", "guarded files: brought (AGENTS.md)"],
  ] as [string, string, string, string | null, string, string][])
    expect(sentenceOf(change(subject, field, value, reason), "operator"), sentence).toEqual({ who, sentence });
});

test("the history leaves out what only egregore needs", () => {
  for (const [subject, field] of [
    ["#4/scribe", "state"], ["#4/scribe", "outcome"], ["#4/scribe", "told"],
    ["#4", "wait"], ["#4", "label"], ["#4", "stage"], ["PR 7", "review"], ["PR 7", "comment"], ["PR 7", "told"],
  ]) expect(sentenceOf(change(subject, field, "x")), `${subject} ${field}`).toBe(null);
  expect(sentenceOf(change("PR 7", "CI", "unfinished"))).toBe(null);
});

test("the history has a heading for each visit to a step, newest first, with how long it took", () => {
  // Setup
  const steps = [
    moved("queued", 0), moved("spec", HOUR), moved("spec_review", 2 * HOUR), moved("spec", 5 * HOUR, "operator"),
    moved("spec_review", 6 * HOUR), moved("implementation", 7 * HOUR, "aeon"),
  ];
  const history = [
    change("#4", "spec review", "denied", "no tests", 4 * HOUR), change("#4", "spec review", "approved", null, 6.5 * HOUR),
    change("#4/builder", "implement", "live", null, 7 * HOUR),
  ];
  const questions = [{ asked_at: 8 * HOUR, answer: { by: "someone", text: "Yes.", at: 9 * HOUR } }];

  // Execute
  const visits = historyOf(item({ steps, history, questions }), 10 * HOUR);

  // Assert
  expect(visits.map(({ name, took, entries }: any) => [name, took / HOUR, ...entries.map((entry: any) => `${entry.who}: ${entry.sentence}`)])).toEqual([
    ["Implementation", 3, "operator: Answered: Yes.", "agent: Put a question on the board", "agent: builder started"],
    ["Spec review", 1, "aeon: Approved the spec"],
    ["Spec", 1],
    ["Spec review", 3, "aeon: Sent the spec back: no tests"],
    ["Spec", 1],
    ["Queued", 1, "egregore: Entered the queue"],
  ]);
});

test("a ruling is credited to who gave it, and shows once whether or not the ledger recorded it", () => {
  const recorded = change("#4", "spec review", "approved", null, 10_000);
  const said = (history: any[], ruling: object | null) =>
    historyOf(item({ history, spec: { revision: 1, ruling } }), 90_000)[0].entries.map(({ who, sentence }: any) => `${who}: ${sentence}`);
  const approved = { verdict: "approved", by: "someone", reason: "", at: 9_000 };

  expect(said([recorded], { ...approved, by: "aeon" })).toEqual(["aeon: Approved the spec"]);
  expect(said([recorded], approved)).toEqual(["operator: Approved the spec"]);
  expect(said([], { ...approved, verdict: "denied", reason: "No tests" })).toEqual(["operator: Sent the spec back: No tests"]);
  expect(said([recorded], { ...approved, at: 60_000 })).toEqual(["operator: Approved the spec", "aeon: Approved the spec"]);
  expect(said([recorded], null)).toEqual(["aeon: Approved the spec"]);
});

test("an issue without steps lists its entries without a heading", () => {
  const [visit, ...others] = historyOf(item({ history: [change("PR 7", "state", "open", null, 1), change("PR 7", "CI", "passed", null, 2)] }), 9);

  expect(others).toEqual([]);
  expect(visit.name).toBe(null);
  expect(visit.entries.map(({ sentence }: any) => sentence)).toEqual(["CI passed", "Opened the pull request"]);
});

test("every entry of the history shows once, whatever the order of the times", () => {
  // A seeded generator repeats a failure.
  let seed = 7;
  const upTo = (limit: number) => (seed = (seed * 48271) % 2147483647) % limit;
  const some = <T,>(most: number, make: (index: number) => T) => Array.from({ length: upTo(most) }, (_, index) => make(index));
  for (let round = 0; round < 500; round++) {
    // Setup
    const steps = some(6, () => moved(ORDER[upTo(6)], upTo(20), [null, "operator", "aeon"][upTo(3)]));
    const history = some(8, (index) => change("#4", `field ${index}`, "x", null, upTo(20)));
    const questions = some(3, (index) => ({ asked_at: upTo(20), answer: { by: "aeon", text: `answer ${index}`, at: upTo(20) } }));

    // Execute
    const visits = historyOf(item({ steps, history, questions }), 20);

    // Assert
    const shown = visits.flatMap(({ entries }: any) => entries.map(({ sentence }: any) => sentence)).filter((said: string) => said !== "Entered the queue");
    const wanted = [
      ...history.map(({ field }) => `${field}: x`), ...questions.flatMap(({ answer }) => ["Put a question on the board", `Answered: ${answer.text}`]),
    ];
    expect(shown.sort()).toEqual(wanted.sort());
    expect(visits.length).toBe(Math.max(1, steps.length));
  }
});
