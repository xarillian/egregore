import { expect, test } from "bun:test";
import { CONTEXT_LIMIT, EFFORT, HARNESSES, ROLE, ROLE_MORE, contextLimit, s, slotCells } from "../defaults/mods/config/settings.js";
import { Values, dotted, steps } from "../defaults/mods/config/values.js";
import { load, named, schema, source } from "./test-support";

const { addFallback, approve, needsApproval, partsOf, removeFallback, rowsOf } =
  await load("archons", "rows.js", "({ addFallback, approve, needsApproval, partsOf, removeFallback, rowsOf })",
    { CONTEXT_LIMIT, EFFORT, HARNESSES, ROLE, ROLE_MORE, contextLimit, s, slotCells });
const { about, ago, refusedName, sender, sessionRefusal, status, terminalOf, wakeLines, wakeRefusal } =
  await load("archons", "states.js", "({ about, ago, refusedName, sender, sessionRefusal, status, terminalOf, wakeLines, wakeRefusal })");

const APP = "acme/app";
const CONFIG = "/home/config.toml";
const FOLDER = "/home/archons";
const APP_FOLDER = "/app/.agents/archons";
const MINUTE = 60_000;
const file = (value: unknown) => ({ value, source: "file" });
const fallback = (value: unknown) => ({ value, source: "egregore" });

const archon = (name: string, given: object = {}, more: object = {}) => ({
  name, full_name: name, path: `${FOLDER}/${name}.toml`, key: [] as string[], error: null, settings: given,
  prompt: { path: `${FOLDER}/${name}.md`, text: "# Goal\n\nKeep the queue short.\n" as string | null }, ...more,
});
const docs = (given: object = {}, more: object = {}) => archon("docs", given, {
  full_name: "acme__app__docs", path: `${APP_FOLDER}/docs.toml`, prompt: { path: `${APP_FOLDER}/docs.md`, text: "Write the docs.\n" }, ...more,
});
const place = (project: string | null, path: string, given: object, archons: object[]) => ({
  project, root: project && "/app", path, error: null, warning: null, settings: given, ci: null, rules: [], documents: [], lists: [], templates: [], issue_templates: null, placeholders: { path: `${path}.ftl`, texts: {}, error: null },
  skills: [], commands: [], servers: [], archons,
});

function values({ machine = {}, global = [archon("triage")], project = [docs()] }: { machine?: object; global?: object[]; project?: object[] } = {}) {
  const v = new Values();
  v.load({ places: [place(null, CONFIG, machine, global), place(APP, "/app/.agents/egregore.toml", {}, project)], error: null });
  return v;
}

const all = (v: any) => [...v.archons(null), ...v.archons(APP)];
const called = (v: any, name: string) => all(v).find(found => found.name === name);
const rows = (v: any, of: any) => partsOf(of).flatMap(([part]: [string]) => rowsOf(v, of, part));
const row = (v: any, of: any, name: string) => rows(v, of).find((found: any) => found.name === name);
const drafted = (v: any) => v.changes().map(({ path, key, ...value }: any) => [path, key ? dotted(key) : "", "text" in value ? value.text : value.value]);
const slots = (v: any, role: string) => v.slotsOf(role).map(({ fields }: any) => fields);

// Values ----------------------------------------------------------------------

test("the archons are listed by place and by name, with those of the draft among them", () => {
  const v = values({ global: [archon("triage"), archon("herald")] });

  expect(v.addArchon(null, "scribe")).toBe("scribe");
  expect(v.addArchon(APP, "a-note")).toBe("acme__app__a-note");

  expect(v.archons(null).map(({ name }: any) => name)).toEqual(["herald", "scribe", "triage"]);
  expect(v.archons(APP).map(({ name }: any) => name)).toEqual(["a-note", "docs"]);
  expect(called(v, "scribe").isNew).toBe(true);
  expect(called(v, "triage").isNew).toBeFalsy();
});

test("a new archon of a project gets the name that egregore reads its file under", () => {
  const nameIn = (project: string, name: string) => {
    const v = new Values();
    v.load({ places: [place(null, CONFIG, {}, []), place(project, "/app/.agents/egregore.toml", {}, [])], error: null });
    return v.addArchon(project, name);
  };

  expect(nameIn("Acme/my_app", "docs")).toBe("acme__my_app__docs");
  expect(nameIn("acme/app.js", "docs")).toBe("acme__app___2e-js__docs");
  expect(nameIn("acme/_app", "docs")).toBe("acme_____5f-app__docs");
  expect(nameIn("acme/a__b", "release_")).toBe("acme__a___5f-___5f-b__release___5f-");
});

test("a new archon is one change, also after its settings and prompt change", () => {
  const v = values();

  v.addArchon(null, "scribe");
  v.setPrompt(called(v, "scribe"), "Write.");
  v.setArchon(called(v, "scribe"), ["agent_wakes_per_day"], 5);

  expect(v.count()).toBe(1);
  expect(drafted(v)).toEqual([[`${FOLDER}/scribe.toml`, "harness", "claude"], [`${FOLDER}/scribe.toml`, "prompt_file", "scribe.md"],
    [`${FOLDER}/scribe.md`, "", "Write."], [`${FOLDER}/scribe.toml`, "agent_wakes_per_day", 5]]);
});

test("removing a new archon leaves no change", () => {
  const v = values();
  v.addArchon(null, "scribe");
  addFallback(v, called(v, "scribe"));

  v.removeArchon(called(v, "scribe"));

  expect(v.changes()).toEqual([]);
});

test("removing an archon removes its files, its slots, its skills, and its approval as one change", () => {
  const v = values({ machine: {
    "role_slots[0].role": file("spec"), "role_slots[0].harness": file("claude"), "role_slots[1].role": file("acme__app__docs"), "role_slots[1].harness": file("pi"),
    "agents.acme__app__docs.skills": file(["~/s"]), 'projects."acme/app".archons.docs.swarm_grants': file(["logs"]),
  } });

  v.removeArchon(called(v, "docs"));

  expect(v.count()).toBe(1);
  expect(drafted(v).map(([path, key, value]: any) => [path, key, value]).sort()).toEqual([
    [`${APP_FOLDER}/docs.md`, "", null], [`${APP_FOLDER}/docs.toml`, "", null], [CONFIG, "agents.acme__app__docs", null],
    [CONFIG, 'projects."acme/app".archons.docs', null], [CONFIG, "role_slots[1]", null],
  ].sort());
  expect(v.archons(APP)).toEqual([]);
});

test("a prompt that another archon names, or that is outside the folder, stays when its archon goes", () => {
  const shared = { prompt: { path: `${FOLDER}/both.md`, text: "Both." } };
  const outside = { prompt: { path: "/notes/own.md", text: "Mine." } };
  const v = values({ global: [archon("one", {}, shared), archon("two", {}, shared), archon("three", {}, outside)] });

  v.removeArchon(called(v, "one"));
  v.removeArchon(called(v, "three"));

  expect(drafted(v)).toEqual([[`${FOLDER}/one.toml`, "", null], [`${FOLDER}/three.toml`, "", null]]);
});

test("an archon of a table is changed and removed in the machine config", () => {
  const table = archon("old", { harness: file("pi") }, { path: CONFIG, key: ["archons", "old"], prompt: { path: `${FOLDER}/old.md`, text: null } });
  const v = values({ machine: { "archons.old.harness": file("pi") }, global: [table] });

  v.setPrompt(called(v, "old"), "Help.");
  expect(drafted(v)).toEqual([[`${FOLDER}/old.md`, "", "Help."], [CONFIG, "archons.old.prompt_file", `${FOLDER}/old.md`]]);
  v.removeArchon(called(v, "old"));

  expect(drafted(v)).toEqual([[CONFIG, "archons.old", null]]);
});

test("the first prompt of an archon without one also names its file, and an emptied one takes both back", () => {
  const v = values({ global: [archon("triage", {}, { prompt: { path: `${FOLDER}/triage.md`, text: null } })] });

  v.setPrompt(called(v, "triage"), "Sort.");
  expect(drafted(v)).toEqual([[`${FOLDER}/triage.md`, "", "Sort."], [`${FOLDER}/triage.toml`, "prompt_file", "triage.md"]]);
  v.setPrompt(called(v, "triage"), "");

  expect(v.changes()).toEqual([]);
});

test("an archon that names no prompt does not read the file beside it until its settings name it", () => {
  const v = values({ global: [archon("triage")] });
  const path = `${FOLDER}/triage.toml`;
  expect(v.isPromptUnused(called(v, "triage"))).toBe(true);

  v.setPrompt(called(v, "triage"), "Sort.");
  expect(drafted(v)).toEqual([[`${FOLDER}/triage.md`, "", "Sort."], [path, "prompt_file", "triage.md"]]);
  v.discard();
  v.namePrompt(called(v, "triage"));

  expect(drafted(v)).toEqual([[path, "prompt_file", "triage.md"]]);
  expect(v.isPromptUnused(called(v, "triage"))).toBe(false);
});

test("a table without keys can be removed, and its events go with it", () => {
  const byTable = fallback(["pr_merged", "pr_closed"]);
  const table = archon("old", {}, { path: CONFIG, key: ["archons", "old"], prompt: { path: `${FOLDER}/old.md`, text: null } });
  const v = values({ global: [archon("triage", { "watch.factory.events": byTable }), table] });

  row(v, called(v, "triage"), "Wake on events").put([]);
  expect(v.readArchon(called(v, "triage"), ["watch", "factory", "events"]).value).toBe(null);
  v.removeArchon(called(v, "old"));

  expect(drafted(v)).toEqual([[`${FOLDER}/triage.toml`, "watch.factory", null], [CONFIG, "archons.old", null]]);
});

test("the last key of a schedule or of the events takes its table with it, and an earlier one does not", () => {
  const given = { "schedule.every_minutes": file(30), "schedule.daily_hours": file([9]), "watch.factory.events": file(["pr_merged"]) };
  const v = values({ global: [archon("triage", given)] });
  const path = `${FOLDER}/triage.toml`;

  v.setArchon(called(v, "triage"), ["schedule", "every_minutes"], null);
  expect(drafted(v)).toEqual([[path, "schedule.every_minutes", null]]);
  v.setArchon(called(v, "triage"), ["schedule", "daily_hours"], null);
  row(v, called(v, "triage"), "Wake on events").put([]);
  expect(drafted(v)).toEqual([[path, "schedule", null], [path, "watch.factory", null]]);
  v.setArchon(called(v, "triage"), ["schedule", "every_minutes"], 45);

  expect(drafted(v)).toEqual([[path, "watch.factory", null], [path, "schedule.every_minutes", 45]]);
});

test("turning the aeon off removes its table and its slots, and turning it on again brings both back", () => {
  const machine = { "aeon.effort": file("high"), "aeon.watch_minutes": fallback(15), "role_slots[0].role": file("aeon"), "role_slots[0].harness": file("claude") };
  const v = values({ machine });
  expect(v.isAeonOn()).toBe(true);

  v.turnAeonOff();
  expect(drafted(v)).toEqual([[CONFIG, "role_slots[0]", null], [CONFIG, "aeon", null]]);
  expect(v.isAeonOn()).toBe(false);
  v.turnAeonOn();

  expect(v.changes()).toEqual([]);
  expect(v.isAeonOn()).toBe(true);
});

test("an aeon that has no table starts with one", () => {
  const v = values();
  expect(v.isAeonOn()).toBe(false);

  v.turnAeonOn();

  expect(v.isAeonOn()).toBe(true);
  expect(drafted(v)).toEqual([[CONFIG, "aeon.watch_minutes", 15]]);
});

// Harness ---------------------------------------------------------------------

test("the first fallback copies the archon's choice into an entry before it, and removing it puts the choice back", () => {
  const v = values({ global: [archon("triage", { harness: file("claude"), model: file("opus") })] });
  const triage = () => called(v, "triage");

  addFallback(v, triage());
  expect(slots(v, "triage")).toEqual([
    { role: "triage", harness: "claude", model: "opus", daytime_slots: 1, nighttime_slots: 1 }, { role: "triage", harness: "antigravity", daytime_slots: 1, nighttime_slots: 1 },
  ]);
  removeFallback(v, triage(), v.slotsOf("triage")[1]);

  expect(v.changes()).toEqual([]);
});

test("the model of another harness does not come back when the last fallback goes", () => {
  const v = values({ global: [archon("triage", { harness: file("claude"), model: file("opus") })] });
  addFallback(v, called(v, "triage"));
  const [first] = v.slotsOf("triage");
  v.writeSlot(first, { ...first.fields, harness: "pi", model: null });

  removeFallback(v, called(v, "triage"), v.slotsOf("triage")[1]);

  expect(drafted(v)).toEqual([[`${FOLDER}/triage.toml`, "harness", "pi"], [`${FOLDER}/triage.toml`, "model", null]]);
});

test("an entry that lost its model moves into a new one without an empty value", () => {
  const machine = { "role_slots[0].role": file("triage"), "role_slots[0].harness": file("claude"), "role_slots[0].model": file("opus") };
  const v = values({ machine });
  v.setSlot(v.slotsOf("triage")[0], "model", null);
  v.addSlot({ role: "triage", harness: "pi" });

  v.moveSlot(v.slotsOf("triage")[0], 1);

  expect(slots(v, "triage")[1]).toEqual({ role: "triage", harness: "claude" });
});

test("a fallback runs on a harness that has slots, before one that egregore would refuse", () => {
  const v = values({ machine: { "harnesses.claude.daytime_slots": file(1), "harnesses.pi.daytime_slots": file(1) }, global: [archon("triage")] });

  addFallback(v, called(v, "triage"));

  expect(slots(v, "triage").map(({ harness }: any) => harness)).toEqual(["claude", "pi"]);
});

test("the harness rows change the first entry once there is one, and a moved fallback takes its place in the order", () => {
  const v = values({ global: [archon("triage", { harness: file("claude") })] });
  const triage = called(v, "triage");
  expect(row(v, triage, "Harness").archon.name).toBe("triage");

  addFallback(v, triage);
  addFallback(v, triage);
  expect(row(v, triage, "Harness").slot.index).toBe(0);
  v.moveSlot(v.slotsOf("triage")[2], -1);

  expect(slots(v, "triage").map(({ harness }: any) => harness)).toEqual(["claude", "pi", "antigravity"]);
});

test("a first entry with a mode stays when the last fallback goes, because an archon's own settings hold no mode", () => {
  const entry = (i: number, harness: string) => ({ [`role_slots[${i}].role`]: file("triage"), [`role_slots[${i}].harness`]: file(harness) });
  const v = values({ machine: { ...entry(0, "claude"), "role_slots[0].mode": file("plan"), ...entry(1, "pi") } });

  removeFallback(v, called(v, "triage"), v.slotsOf("triage")[1]);

  expect(slots(v, "triage")).toEqual([{ role: "triage", harness: "claude", mode: "plan" }]);
});

test("an aeon without entries gets one from its first choice of a harness", () => {
  const v = values({ machine: { "aeon.watch_minutes": file(15) } });
  const harness = row(v, v.aeon(), "Harness");

  v.setSlot(harness.slot, "harness", "claude");

  expect(slots(v, "aeon")).toEqual([{ role: "aeon", daytime_slots: 1, nighttime_slots: 1, harness: "claude" }]);
});

// Access ----------------------------------------------------------------------

test("a permission of a project's archon is written with its approval, and one that goes takes its approval along", () => {
  const v = values();
  const path = `${APP_FOLDER}/docs.toml`;
  const approval = 'projects."acme/app".archons.docs';

  row(v, called(v, "docs"), "Permissions").put(["logs", "observe"]);
  row(v, called(v, "docs"), "Read-only folders").put(["notes", "~/shared", "/app/inside"]);
  expect(drafted(v)).toEqual([[path, "swarm_grants", ["logs", "observe"]], [CONFIG, `${approval}.swarm_grants`, ["logs", "observe"]],
    [path, "read_only_paths", ["notes", "~/shared", "/app/inside"]], [CONFIG, `${approval}.read_only_paths`, ["~/shared", "/app/inside"]]]);
  row(v, called(v, "docs"), "Permissions").put(["logs"]);
  row(v, called(v, "docs"), "Read-only folders").put([]);

  expect(drafted(v)).toEqual([[path, "swarm_grants", ["logs"]], [CONFIG, `${approval}.swarm_grants`, ["logs"]]]);
});

test("an archon that asks for more than the computer approves can be approved", () => {
  const v = values({ project: [docs({ swarm_grants: file(["logs"]), read_only_paths: file(["src"]) })] });
  expect(needsApproval(v, called(v, "docs"))).toBe(true);

  approve(v, called(v, "docs"));

  expect(needsApproval(v, called(v, "docs"))).toBe(false);
  expect(drafted(v)).toEqual([[CONFIG, 'projects."acme/app".archons.docs.swarm_grants', ["logs"]]]);
});

test("a project's archon opens pull requests in its own project alone", () => {
  const v = values();

  row(v, called(v, "docs"), "Open pull requests").put(true);

  expect(drafted(v)).toEqual([[`${APP_FOLDER}/docs.toml`, "implement_in", [APP]]]);
  expect(row(v, called(v, "docs"), "Projects to watch")).toBeUndefined();
});

// Rows ------------------------------------------------------------------------

test("each page has the rows of the prototype first, in its order", () => {
  const given = { harness: file("claude"), "watch.factory.events": file(["pr_merged"]), implement_in: file([APP]) };
  const v = values({ machine: { "aeon.watch_minutes": file(15), "role_slots[0].role": file("aeon"), "role_slots[0].harness": file("claude") }, global: [archon("triage", given)] });
  const names = (of: any, part: string, count: number) => rowsOf(v, of, part).slice(0, count).map((found: any) => found.name);
  const [triage, aeon] = [called(v, "triage"), v.aeon()];

  expect(partsOf(aeon).map(([part]: any) => part)).toEqual(["instructions", "harness", "triggers"]);
  expect(partsOf(triage).map(([part]: any) => part)).toEqual(["instructions", "harness", "triggers", "limits", "access"]);
  expect(names(triage, "instructions", 3)).toEqual(["Skills", "Instruction files", "MCP servers"]);
  for (const of of [triage, aeon]) expect(names(of, "harness", 5)).toEqual(["Harness", "Model", "Effort", "Context limit", "Fallbacks"]);
  expect(names(aeon, "triggers", 9)).toEqual(["Check on work every", "When an item needs you"]);
  expect(names(triage, "triggers", 4)).toEqual(["Wake on events", "Projects to watch", "Wake every", "Wake each day at"]);
  expect(names(triage, "limits", 9)).toEqual(["Wakes by other agents", "Open pull requests", "CPU rate limit", "Memory rate limit"]);
  expect(names(triage, "access", 3)).toEqual(["Open pull requests", "Read-only folders", "Permissions"]);
});

// Every key that the page can change, as `<file>:<key>`, over configs that bring each conditional row onto it.
function changeable() {
  const given = { harness: file("claude"), "watch.factory.events": file(["pr_merged"]), implement_in: file([APP]) };
  const entry = (i: number, role: string) => ({ [`role_slots[${i}].role`]: file(role), [`role_slots[${i}].harness`]: file("claude") });
  const keys = new Set<string>();
  for (const machine of [{}, { "aeon.watch_minutes": file(15), ...entry(0, "aeon"), ...entry(1, "triage"), ...entry(2, "acme__app__docs") }]) {
    const v = values({ machine, global: [archon("triage", given)], project: [docs(given)] });
    for (const of of [v.aeon(), ...all(v)]) for (const found of rows(v, of)) keys.add(`${found.archon ? "archon" : "machine"}:${dotted(found.key)}`);
  }
  return [...keys].map(key => key.split(/:(.*)/s).slice(0, 2));
}

// Settings of an archon and of the aeon that no row draws, with the reason.
const WITHOUT_ROW: [RegExp, string][] = [
  [/^lifecycle$/, "egregore runs every archon on demand, and warns about `resident`"],
  [/^prompt_file$/, "the page edits the prompt, and names its file when it writes the first one"],
  [/^aeon\.instructions$/, "the text box of the first page"],
];

test("every row changes a setting that egregore reads", async () => {
  const keys = { archon: await schema("archon"), machine: await schema("machine") } as Record<string, Set<string>>;

  const unread = changeable().filter(([on, key]) => !named(keys[on], key) && ![...keys[on]].some(name => name.startsWith(`${key}[]`) || name.startsWith(`${key}.`)));

  expect(unread).toEqual([]);
});

test("every setting of an archon and of the aeon has a row, or is listed with the reason", async () => {
  const drawn = changeable();
  const has = (on: string, key: string) => drawn.some(([of, found]) => of === on && named(new Set([key]), found));
  const machine = [...await schema("machine")].filter(key => /^(aeon|notify\.herdr)\./.test(key) || key === "role_slots[].mode");

  const missing = [...[...await schema("archon")].filter(key => !has("archon", key)), ...machine.filter(key => !has("machine", key))]
    .filter(key => !WITHOUT_ROW.some(([pattern]) => pattern.test(key)));

  expect(missing).toEqual([]);
});

test("the default that a row shows is the one that egregore uses", async () => {
  const { properties, $defs } = await source("schemas/archon.schema.json").json();
  const defaultOf = (key: string) => steps(key).reduce((node: any, step: any) => {
    const at = node.$ref ? $defs[node.$ref.split("/").pop()] : [node, ...(node.anyOf ?? [])].map(part => part.$ref ? $defs[part.$ref.split("/").pop()] : part).find(part => part.properties) ?? node;
    return at.properties[step];
  }, { properties }).default;
  const v = values();

  const wrong = rows(v, called(v, "triage")).filter((found: any) => found.archon && found.type === "num" && !found.none && !["context_limit"].includes(dotted(found.key)))
    .filter((found: any) => found.def !== defaultOf(dotted(found.key))).map((found: any) => [dotted(found.key), found.def]);

  expect(wrong).toEqual([]);
});

// What the page says ----------------------------------------------------------

test("the first plain line of a prompt says what its archon is for, also before Save", () => {
  const v = values();
  expect(about(v, called(v, "triage"))).toBe("Keep the queue short.");

  v.setPrompt(called(v, "triage"), "# Goal\n\n- one\n1. two\n  Sort the inbox.\nMore.");
  v.addArchon(null, "scribe");

  expect(about(v, called(v, "triage"))).toBe("Sort the inbox.");
  expect(about(v, called(v, "scribe"))).toBe("No prompt yet");
  expect(about(v, v.aeon())).toBe("Talks with you and watches every agent");
});

const read = (activity: object | null = null, changes: object[] = [], terminals: object[] = []) => ({
  terminals, running: true, archons: activity ? [{ name: "triage", state: "sleeping", next_wake_at: null, mail: [], wakes: [], ...activity }] : [], changes,
});

test("the status of an archon follows its state, the daemon, its next wake, and its events", () => {
  const v = values();
  const triage = called(v, "triage");
  const watches = { ...triage, settings: { "watch.factory.events": file(["pr_merged"]) } };
  const at = new Date(2026, 0, 2, 9, 5).getTime();
  const wake = { kind: "wake", archon: "triage" };
  const inTerminal = (status: string) => [{ address: "t1", state: "live", status, labels: { "egregore.archon": "triage" } }];
  for (const [of, seen, polling, shown] of [
    [{ ...triage, isNew: true }, read(), "polling", "Not saved"],
    [triage, read({ state: "working" }), "polling", "Working"],
    [triage, read({ state: "starting" }), "polling", "Working"],
    [triage, read({}, [wake]), "polling", "Working"],
    [triage, read({}, [], inTerminal("working")), "polling", "Working"],
    [triage, read({}, [], inTerminal("blocked")), "paused", "Working"],
    [triage, read({}, [], inTerminal("done")), "polling", "Asleep until you message it"],
    [triage, read(), "polling", "Starts with the daemon's next pass"],
    [triage, read(), "paused", "Starts after Play"],
    [triage, read(), null, "Asleep until the daemon starts"],
    [triage, { ...read({ state: "working" }, [wake]), running: false }, null, "Asleep until the daemon starts"],
    [triage, read({}), "stopped", "Asleep until the daemon starts"],
    [triage, read({}), "paused", "Asleep until you message it"],
    [{ ...triage, error: "no" }, read(), "polling", "Off"],
    [triage, read({ next_wake_at: at }), "polling", "Wakes in 5 min"],
    [triage, read({ next_wake_at: at - 10 * MINUTE }), "polling", "Wakes in 1 min"],
    [triage, read({ next_wake_at: at + 60 * MINUTE }), "polling", "Wakes at 10:05"],
    [watches, read({ state: "error" }), "polling", "Asleep until the next event"],
    [triage, read({}), "polling", "Asleep until you message it"],
  ] as const) expect(status(of, seen, polling, at - 5 * MINUTE)).toBe(shown);
});

test("an archon is not woken while it works or the daemon holds its wakes back", () => {
  const triage = called(values(), "triage");

  expect(wakeRefusal(triage, read({}), "polling")).toBe(null);
  expect(wakeRefusal(triage, read({}), "paused")).toBe(null);
  expect(wakeRefusal(triage, read({ state: "working" }), "polling")).toBe("It is already awake");
  expect(wakeRefusal(triage, read(), null)).toBe("The daemon is not running");
  expect(wakeRefusal(triage, read(), "polling")).toBe("It has not started yet");
  expect(wakeRefusal(triage, read({}), "stopped")).toBe("The daemon is stopped");
});

test("the session of an archon opens in the live terminal with its label, or in one that the daemon starts", () => {
  // Setup
  const triage = called(values(), "triage");
  const labelled = (address: string, state: string, archon: string) => ({ address, state, labels: { "egregore.archon": archon } });
  const terminals = [{ address: "t1", state: "live" }, labelled("t2", "finished", "triage"), labelled("t3", "live", "docs"), labelled("t4", "live", "triage")];

  // Execute and Assert
  expect(terminalOf(terminals, triage).address).toBe("t4");
  expect(terminalOf(terminals.slice(0, 3), triage)).toBe(undefined);
  expect(sessionRefusal(triage, read({}))).toBe(null);
  expect(sessionRefusal(triage, read())).toBe("It has not started yet");
  expect(sessionRefusal(triage, { ...read({}), running: false })).toBe("The daemon is not running");
});

test("a name that egregore cannot use is refused with the reason", () => {
  const v = values();
  v.addArchon(null, "scribe");

  const refused = [[null, "Docs"], [null, "-a"], [null, ""], [null, "aeon"], [null, "triage"], [null, "scribe"], [APP, "docs"], [null, "docs"], [APP, "triage"]]
    .map(([project, name]) => refusedName(v, project, name));

  const spelling = "Use lowercase letters, numbers, - and _.";
  expect(refused).toEqual([spelling, spelling, spelling, "egregore uses this name.", "This name is taken.", "This name is taken.", "This name is taken.", null, null]);
});

test("a wake says why and how it ended, and an item who sent it and how long ago", () => {
  expect(wakeLines({ trigger: "reoffer", outcome: "completed", tokens: 3120 })).toEqual(["Second try", "Done, 3,120 tokens"]);
  expect(wakeLines({ trigger: "mailbox", outcome: "running", tokens: 0 })).toEqual(["Message or event", "Working"]);
  expect(["operator", "aeon", "archon", "servitor", "system", null].map(role => sender(role))).toEqual(["you", "aeon", "agent", "agent", "egregore", "egregore"]);
  expect([0, 5, 120, 2880].map(minutes => ago(0, minutes * MINUTE))).toEqual(["Now", "5 min", "2 h", "2 d"]);
});
