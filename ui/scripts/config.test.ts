import { expect, test } from "bun:test";
import { QUESTIONS, answer, asked, failureReason, openQuestions, standing } from "../defaults/mods/config/questions.js";
import { DEFAULT_JEV, HARNESSES, groups, harnessCells, pageWarning, pages, rowsOf, ruleRows, search, slotCells } from "../defaults/mods/config/settings.js";
import { STEPS, acts, arrows, counts, nameOf, promptsOf } from "../defaults/mods/config/steps.js";
import { DEFAULTED, Values, commandText, dotted, moved, steps, withLevel, words } from "../defaults/mods/config/values.js";

const APP = "acme/app";
const CONFIG = "/config.toml";
const MANIFEST = "/app/.agents/egregore.toml";
const file = (value: unknown) => ({ value, source: "file" });
const fallback = (value: unknown) => ({ value, source: "egregore" });
const place = (project: string | null, path: string, settings: object) => ({
  project, root: project && "/app", path, error: null, warning: null, settings, ci: null, rules: [], documents: [], lists: [], templates: [], skills: [], commands: [], servers: [],
});

function values(manifest: object = {}, machine: object = {}) {
  const v = new Values();
  v.load({ places: [place(null, CONFIG, machine), place(APP, MANIFEST, manifest)], error: null });
  return v;
}

const issue = (step: string, conditions: { name: string; waits_on?: string }[] = [], project = APP) => ({
  project, step, conditions: conditions.map(({ name, waits_on = "egregore" }) => ({ name, waits_on })),
});

test("a dotted key and its steps are two spellings of the same key", () => {
  for (const key of [["review", "runs"], ["projects", "acme/app", "path"], ["role_slots", 2, "harness"], ["strata", 'a"b.c', "serve"]]) {
    expect(steps(dotted(key))).toEqual(key);
  }
});

test("a change back to the value of the file leaves no change", () => {
  const v = values({ "review.runs": file("ci") });

  v.set(APP, ["review", "runs"], "daemon");
  expect(v.count()).toBe(1);
  v.set(APP, ["review", "runs"], "ci");

  expect(v.count()).toBe(0);
});

test("a reset of a key that the file sets is a change, and one of a key that it does not set is none", () => {
  const v = values({ "review.runs": file("ci"), "review.max_diff_lines": fallback(500) });

  v.set(APP, ["review", "runs"], null);
  v.set(APP, ["review", "max_diff_lines"], null);

  expect(v.changes()).toEqual([{ path: MANIFEST, key: ["review", "runs"], value: null }]);
});

test("a setting that Global gives projects is written under defaults", () => {
  const v = values();

  v.set(null, ["review", "runs"], "ci");
  v.set(null, ["poll_interval_secs"], 60);

  expect(v.changes().map(({ path, key }) => [path, key])).toEqual([[CONFIG, ["defaults", "review", "runs"]], [CONFIG, ["poll_interval_secs"]]]);
});

test("a preview of an older draft is dropped", () => {
  const v = values({ "review.runs": file("ci") });
  v.set(APP, ["review", "runs"], "daemon");
  const { version } = v;

  v.set(APP, ["review", "max_diff_lines"], 900);

  expect(v.show({ places: [], files: [], refusals: [] }, version)).toBe(false);
  expect(v.isPreviewed()).toBe(false);
});

test("removing a new role slot moves the new ones after it up", () => {
  const v = values({}, { "role_slots[0].role": file("spec"), "role_slots[0].harness": file("claude") });
  v.addSlot({ role: "spec", harness: "pi" });
  v.addSlot({ role: "spec", harness: "antigravity" });

  v.removeSlot(v.slots()[1]);

  expect(v.slots().map(({ index, fields }) => [index, fields.harness])).toEqual([[0, "claude"], [1, "antigravity"]]);
});

test("a new rule counts as one change", () => {
  const v = values();

  v.addRule(APP, "issues");

  expect(v.count()).toBe(1);
  expect(v.rules(APP, "issues").map(({ name, rule }) => [name, rule.answers.filter(a => a.passes).map(a => a.name)])).toEqual([["new_rule_1", ["no"]]]);
});

test("a threshold stays between its neighbours", () => {
  const levels = [{ at_least: 0.8, result: "pass" }, { at_least: 0.5, result: "warn" }, { at_least: 0, result: "fail" }];

  expect(moved(levels, 0, 0.1)[0].at_least).toBe(0.51);
  expect(moved(levels, 1, 0.95)[1].at_least).toBe(0.79);
  expect(moved(levels, 1, -1)[1].at_least).toBe(0.01);
  expect(moved(levels, 0, 2)[0].at_least).toBe(1);
});

test("a new threshold goes below the last one above zero", () => {
  const levels = withLevel([{ at_least: 0.8, result: "pass" }, { at_least: 0, result: "fail" }], "warn");

  expect(levels.map(level => level.at_least)).toEqual([0.8, 0.6, 0]);
});

test("a command keeps the words that quotes hold together", () => {
  expect(words('sh -c "cargo test"')).toEqual(["sh", "-c", "cargo test"]);
  expect(words("sh -c 'cargo \"test\"'")).toEqual(["sh", "-c", 'cargo "test"']);
  expect(words('a"b c"d "" e\\ f')).toEqual(["ab cd", "", "e f"]);
});

test("each issue is counted at one step, by the first rule that matches", () => {
  const work = [
    issue("queued"), issue("queued", [{ name: "not_ready", waits_on: "operator" }]), issue("queued", [{ name: "start_with_operator", waits_on: "operator" }]), issue("spec"), issue("spec_review"), issue("implementation"),
    issue("pull_request", [{ name: "fixing_ci", waits_on: "agent" }]), issue("pull_request", [{ name: "ci_repair_delay" }]),
    issue("pull_request", [{ name: "resolving_conflict", waits_on: "agent" }]), issue("pull_request", [{ name: "answering_review", waits_on: "agent" }]),
    issue("pull_request", [{ name: "held_by_review_triage", waits_on: "operator" }]), issue("pull_request", [{ name: "review_triage" }]),
    issue("pull_request", [{ name: "merge" }]), issue("pull_request", [{ name: "ci" }]), issue("pull_request", [{ name: "of_a_later_egregore" }]),
    issue("spec", [{ name: "stalled_with_operator", waits_on: "operator" }]), issue("pull_request", [{ name: "stalled_with_operator", waits_on: "operator" }]),
    issue("merged"), issue("queued", [], "acme/other"),
  ];

  expect(counts(work, APP)).toEqual({
    queue: 1, backlog: 1, issues: 1, spec: 1, specreview: 1, stall: 2, build: 1, cirepair: 2, conflict: 1, fix: 1, yours: 1, review: 1, merge: 1, ci: 2, merged: 1,
  });
});

test("the steps that a setting turns off are off", () => {
  const off = (settings: object) => STEPS.filter(step => step.isOff(values(settings), APP)).map(step => step.id);

  expect(off({})).toEqual(["spec", "specreview", "merge"]);
  expect(off({ "spec.enabled": file(true), "review.auto_merge": file("squash") })).toEqual([]);
  expect(off({ "spec.enabled": file(true), "review.auto_merge": file("squash"), "classifier.backend": file("none"), "ci.max_repair_attempts": file(0) })).toEqual(["issues", "conflict", "cirepair", "fix"]);
});

test("the spec review names who approves a spec, and lists the aeon's prompt only when the aeon reviews it", () => {
  const step = STEPS.find(({ id }) => id === "specreview");
  const review = (settings: object) => {
    const v = values(settings);
    return [acts(step, v, APP).who, promptsOf(step, v, APP).length];
  };

  expect(review({})).toEqual([["aeon"], 1]);
  expect(review({ "spec.approval": file("operator") })).toEqual([["you"], 0]);
  expect(review({ "spec.approval": file("both") })).toEqual([["aeon", "you"], 1]);
});

test("the arrow to the backlog is gone when a failed issue does not move", () => {
  const count = (onFail: string) => arrows(values({ "triage.on_fail": file(onFail) }), APP).length;

  expect(count("comment")).toBe(count("move") - 1);
  expect(count("none")).toBe(count("move_and_comment") - 1);
});

test("a project on GitLab opens merge requests", () => {
  const step = STEPS.find(({ id }) => id === "pr");

  expect(nameOf(step, values({ "forge.kind": file("gitlab") }), APP)).toBe("Merge request");
  expect(nameOf(step, values(), APP)).toBe("Pull request");
});

test("a search finds settings by name and key, and pages by name and group", () => {
  const v = values();

  expect(search(v, null, "keep_awake").rows.map(([page, rows]) => [page.id, rows.map(row => row.name)])).toEqual([["daemon", ["Keep awake"]]]);
  expect(search(v, APP, "library").pages.map(page => page.id)).toEqual(["skills", "commands", "files", "templates", "placeholders"]);
  expect(search(v, APP, "no such thing")).toEqual({ pages: [], rows: [] });
});

test("the states of an issue are shown for Linear alone", () => {
  const names = (kind: string) => rowsOf(values({ "tracker.kind": file(kind) }), APP, pages(APP).find(page => page.id === "project")).map(row => row.name);

  expect(names("linear")).toContain("Backlog");
  expect(names("github")).not.toContain("Backlog");
  expect(names("github")).toContain("Priorities, highest first");
});

test("every page belongs to one group", () => {
  for (const project of [null, APP]) {
    const ids = groups(project).flatMap(([, list]) => list.map(page => page.id));
    expect(new Set(ids).size).toBe(ids.length);
  }
});

test("removing a table drops the changes in it, and leaves a change only for a table that the file has", () => {
  const v = values({ "agents.spec.mcp_servers": file(["docs"]) }, { "strata.old.serve": file(["run"]) });
  v.set(null, ["strata", "old", "stop"], ["kill"]);
  v.set(null, ["strata", "new", "serve"], ["run"]);

  v.removeTable(null, ["strata", "old"]);
  v.removeTable(null, ["strata", "new"]);
  v.removeTable(APP, ["agents", "spec", "mcp_servers", "docs"]);
  v.load({ places: v.live, error: null });

  expect(v.changes()).toEqual([{ path: CONFIG, key: ["strata", "old"], value: null }, { path: MANIFEST, key: ["agents", "spec", "mcp_servers", "docs"], value: null }]);
});

test("the lints page warns of a local judge only where CI would ask it, as the project's own file says", () => {
  const warns = (manifest: object) => pageWarning(values(manifest), APP, "lints") !== null;
  const inherited = { value: "local", source: "defaults" };

  expect(warns({ "lint.backend": file("local") })).toBe(true);
  expect(warns({ "classifier.backend": file("local") })).toBe(true);
  expect(warns({ "lint.backend": file("local"), "lint.run": file("before") })).toBe(false);
  expect(warns({ "classifier.backend": file("local"), "lint.backend": file("jev") })).toBe(false);
  expect(warns({ "lint.backend": inherited })).toBe(false);
});

test("snags for another repository take the priorities that egregore gives every repository", () => {
  const shown = (target: string) => rowsOf(values({ "snags.target": file(target), "labels.priority": file(["now", "soon", "later"]) }), APP, pages(APP).find(page => page.id === "snags"))
    .find(row => row.name === "Priority of a repair").def;

  expect(shown("tracker")).toBe("soon");
  expect(shown("github")).toBe("p1");
});

test("every command reads back as it was shown", () => {
  const parts = ["a", " ", '"', "'", "\\", "\n", "\t", "é", "*"];
  const all = [[], ...parts.map(a => [a]), ...parts.flatMap(a => parts.map(b => [a, b])), ...parts.flatMap(a => parts.flatMap(b => parts.map(c => [a, b, c])))].map(word => word.join(""));

  for (const word of all) expect(words(commandText(["sh", word, "end"]))).toEqual(["sh", word, "end"]);
});

const RULE = "/app/.agents/lints/names.yml";
const DOCUMENT = "/app/AGENTS.md";
function withFiles(text = "Be brief.") {
  const v = values();
  const app = { ...v.livePlace(APP), documents: [{ path: DOCUMENT, text }], rules: [{ path: RULE, kind: "lints", name: "names", error: null, rule: { question: "?", answers: [], options: {} } }] };
  const places = [v.livePlace(null), app];
  v.load({ places, error: null });
  return v;
}

test("deleting a rule that the project has is a change", () => {
  const v = withFiles();

  v.deleteRule(v.rules(APP, "lints")[0]);

  expect(v.changes()).toEqual([{ path: RULE, text: null }]);
  expect(v.rules(APP, "lints")).toEqual([]);
});

test("a drafted text is refused once someone else changes its file", () => {
  const v = withFiles();
  v.setText(DOCUMENT, "Be brief and kind.");
  const before = v.refusals();

  v.load({ places: withFiles("Be brief.\nAnd test.").live, error: null });

  expect(before).toEqual([]);
  expect(v.refusal(DOCUMENT)).toContain("changed since you began to edit it");
});

test("what a person changes while a save runs stays in the draft", () => {
  const v = withFiles();
  v.setText(DOCUMENT, "First");
  v.set(null, ["undo_secs"], 9);
  const sent = new Map(v.draft);
  v.setText(DOCUMENT, "Second");

  v.load({ places: withFiles("First").live, error: null });
  v.settle(sent);

  expect(v.changes()).toEqual([{ path: DOCUMENT, text: "Second" }]);
  expect(v.refusals()).toEqual([]);
});

test("a file belongs to the nearest project", () => {
  const v = values();
  v.load({ places: [...v.live, { ...place("acme/inner", "/app/inner/.agents/egregore.toml", {}), root: "/app/inner" }], error: null });

  expect(v.ownerOf("/app/inner/AGENTS.md").project).toBe("acme/inner");
  expect(v.ownerOf("/app/AGENTS.md").project).toBe(APP);
  expect(v.ownerOf(CONFIG)).toBe(null);
});

test("a project shows what Global sets for a role until its own file sets it", () => {
  const key = ["agents", "spec", "model_attribution"];
  const read = (manifest: object) => values(manifest, { "agents.spec.model_attribution": file(true) }).read(APP, key);

  expect(read({})).toMatchObject({ value: true, own: false, fromGlobal: true });
  expect(read({ "agents.spec.model_attribution": file(false) })).toMatchObject({ value: false, own: true, fromGlobal: false });
});

const pageRows = (project: string | null, id: string, manifest: object = {}, machine: object = {}) =>
  rowsOf(values(manifest, machine), project, pages(project).find(page => page.id === id));
const rowNames = (...args: Parameters<typeof pageRows>) => pageRows(...args).map(row => row.name);

test("snags offer the priorities of the place that they go to, and none when they stay here", () => {
  const priority = (manifest: object) => {
    const row = pageRows(APP, "snags", manifest).find(row => row.name === "Priority of an improvement");
    return row && [row.of.map(([name]) => name), row.def];
  };

  expect(priority({ "labels.priority": file(["now", "soon", "later"]) })).toEqual([["now", "soon", "later"], "later"]);
  expect(priority({ "snags.target": file("linear") })).toEqual([["Urgent", "High", "Medium", "Low"], "Medium"]);
  expect(priority({ "snags.target": file("ledger") })).toBeUndefined();
  expect(pageRows(APP, "snags", { "snags.target": file("linear") }).every(row => row.help)).toBe(true);
});

test("each judge brings its own settings, and lints without one have none", () => {
  expect(rowNames(APP, "issues", { "classifier.backend": file("jev") })).toContain("Jev version");
  expect(rowNames(APP, "issues", { "classifier.backend": file("harness") })).toEqual(expect.arrayContaining(["Command", "Votes per question"]));
  expect(rowNames(APP, "issues", { "classifier.backend": file("local") })).not.toContain("Jev version");
  expect(rowNames(APP, "lints", { "lint.backend": file("none") })).toEqual(["Judge"]);
  expect(rowNames(APP, "lints", { "lint.backend": file("none"), "classifier.backend": file("jev") })).not.toEqual(rowNames(APP, "issues", { "classifier.backend": file("jev") }));
});

test("review triage in CI reads the project alone, and on this computer it follows Global", () => {
  const v = values({ "review.max_diff_lines": { value: 900, source: "defaults" } });
  const read = () => v.read(APP, ["review", "max_diff_lines"], true);

  expect(read()).toMatchObject({ value: 900, fromGlobal: true });
  v.livePlace(APP).ci = { "review.max_diff_lines": 500 };
  expect(read()).toMatchObject({ value: 500, fromGlobal: false });
});

test("review triage in CI warns of a judge that runs only on this computer", () => {
  const warns = (runs: string) => pageWarning(values({ "classifier.backend": file("local"), "review.runs": file(runs) }), APP, "review") !== null;

  expect(warns("ci")).toBe(true);
  expect(warns("daemon")).toBe(false);
});

test("self-review shows its steps while it is on, and the ones of the harness that is picked", () => {
  const names = (manifest: object, harness: string) => rowsOf(values(manifest), APP, pages(APP).find(page => page.id === "build"), { harness });
  const steps = (harness: string) => names({}, harness).find(row => row.name === "Steps").key;

  expect(steps("claude")).toEqual(["review", "passes", "claude"]);
  expect(steps("pi")).toEqual(["review", "passes", "pi"]);
  expect(names({ "review.self": file(false) }, "claude").map(row => row.name)).not.toContain("Steps");
});

test("the backlog of a Linear project has a default, and other trackers have no status for it", () => {
  expect(pageRows(APP, "project", { "tracker.kind": file("linear") }).find(row => row.name === "Backlog").def).toBe("Todo");
  expect(rowNames(APP, "project", { "tracker.kind": file("forgejo") })).not.toContain("Backlog");
});

test("no context limit is above a million tokens, and Claude Code takes none under 100,000", () => {
  const limits = Object.fromEntries(HARNESSES.map(([harness]) => [harness, harnessCells(harness).find(cell => cell.name === "Context limit")]));

  expect(Object.values(limits).map(cell => cell.most)).toEqual([1000000, 1000000, 1000000]);
  expect(limits.claude.least).toBe(100000);
});

test("a rule takes the thresholds of its own step until its file has some, with the results of that step", () => {
  const list = (at_least: number, below: string) => [{ at_least, result: "pass" }, { at_least: 0, result: below }];
  const v = values({ "triage.thresholds": file(list(0.7, "ask")), "review.thresholds": file(list(0.9, "fix")), "lint.thresholds": file(list(0.6, "warn")) });
  const row = (kind: string) => ruleRows(v, APP, { kind }).find(row => row.name === "Confidence");
  const results = (kind: string) => row(kind).of.map(([result]) => result);

  expect(["issues", "review", "lints"].map(kind => row(kind).def)).toEqual([list(0.7, "ask"), list(0.9, "fix"), list(0.6, "warn")]);
  expect(["issues", "review", "lints"].map(results)).toEqual([["pass", "ask", "fail"], ["pass", "fix", "hold"], ["pass", "warn", "fail", "hold"]]);
});

test("issue triage and review triage each edit their own thresholds", () => {
  const key = (id: string) => dotted(pageRows(APP, id).find(row => row.name === "Confidence").key);

  expect(["issues", "review", "lints"].map(key)).toEqual(["triage.thresholds", "review.thresholds", "lint.thresholds"]);
});

type Schema = Record<string, any>;

// Every setting that a schema documents, by dotted key. `<name>` stands for a name that the operator picks, and `[]`
// for an entry of a list of tables.
function schemaKeys(root: Schema) {
  const found = new Set<string>();
  const walk = (node: Schema, key: string) => {
    const at = node.$ref ? root.$defs[node.$ref.split("/").pop()] : node;
    const parts = [at, ...["anyOf", "oneOf", "allOf"].flatMap(name => at[name] ?? [])];
    let isTable = false;
    const into = (child: unknown, next: string) => {
      if (typeof child !== "object" || child === null) return;
      isTable = true;
      walk(child, next);
    };
    for (const part of parts) {
      if (part !== at && part.$ref) into(part, key);
      for (const [name, child] of Object.entries(part.properties ?? {})) into(child, key ? `${key}.${name}` : name);
      if (Object.keys(part.additionalProperties ?? {}).length) into(part.additionalProperties, `${key}.<name>`);
      const items = part.items?.$ref ? root.$defs[part.items.$ref.split("/").pop()] : part.items;
      if (items?.properties) into(items, `${key}[]`);
    }
    if (!isTable) found.add(key);
  };
  walk(root, "");
  return found;
}

const source = (path: string) => Bun.file(new URL(`../../${path}`, import.meta.url));
const schema = async (name: string) => schemaKeys(await source(`schemas/${name}.schema.json`).json());

test("the page writes the tables that `[defaults]` takes under it, and no others", async () => {
  const { properties } = await source("schemas/machine.schema.json").json();

  expect([...DEFAULTED].sort()).toEqual(Object.keys(properties.defaults.properties).sort());
});

test("the page offers the version of Jev that egregore uses without a setting", async () => {
  const config = await source("crates/config/src/config/mod.rs").text();

  expect(config.match(/DEFAULT_JEV_MODEL: &str = "(.+)"/)?.[1]).toBe(DEFAULT_JEV);
});

// Configs that bring every conditional row onto a page.
const VARIANTS = [
  {}, { "tracker.kind": "linear", "forge.kind": "gitlab", "snags.target": "github", "classifier.backend": "harness", "lint.backend": "harness", "spec.enabled": true },
  { "tracker.kind": "forgejo", "snags.target": "linear", "classifier.backend": "jev", "lint.backend": "jev" }, { "lint.backend": "local", "classifier.backend": "local" },
];
const MACHINE = { "decision.models.big.path": file("/big"), "strata.local.serve": file([]), "review.passes.claude": fallback(["/code-review medium"]) };

function drawn(project: string | null) {
  const keys = new Set<string>();
  for (const variant of VARIANTS) for (const [harness] of HARNESSES) {
    const v = values({ ...Object.fromEntries(Object.entries(variant).map(([key, value]) => [key, file(value)])), "review.passes.claude": fallback(["/code-review medium"]) }, MACHINE);
    const slot = { index: 0, fields: { role: "spec", harness } };
    const rows = pages(project).flatMap(page => rowsOf(v, project, page, { harness }));
    const cells = project === null ? [...harnessCells(harness), ...slotCells(v, slot)] : [];
    for (const row of [...rows, ...cells]) if (row.key.length && !["head", "named", "tabs"].includes(row.type)) keys.add(`${row.on === "computer" ? "computer" : ""}:${dotted(row.key)}`);
  }
  return [...keys].map(key => key.split(/:(.*)/s).slice(0, 2));
}

// The schema's name for a key that the page draws.
const named = (keys: Set<string>, key: string) => [...keys].find(name => {
  const [wanted, given] = [name.replaceAll("[]", ".[]").split("."), steps(key)];
  return wanted.length === given.length && wanted.every((part, i) => part === given[i] || part === "<name>" || part === "[]");
});

// Settings that no row draws, with where the operator finds each.
const ELSEWHERE: [RegExp, string][] = [
  [/^(aeon|archons)\./, "#622, the pages of the aeon and the archons"],
  [/^projects\.<name>\.archons\./, "#622, the pages of the aeon and the archons"],
  [/^notify\.herdr\./, "#622, because it points Herdr at the terminal of the aeon"],
  [/^role_slots\[\]\.mode$/, "#622, because only the aeon and the archons take one"],
  [/^github_app\./, "#624, the page of the GitHub App"],
  [/^pickup\./, "Setup, and #617, the filter on Home"],
  [/^role_slots\[\]\.role$/, "Harnesses, where Add harness sets it"],
  [/^agents\.<name>\.commands$/, "the table of the Commands page"],
  [/^agents\.<name>\.mcp_servers\./, "New server, and only the name of a server is ever shown"],
  [/^tracker\.states\./, "the rows of the other spelling, `tracker.ready_state` and its like"],
  [/^(triage|review|lint)\.thresholds\[\]\./, "the row of the list, such as `lint.thresholds`"],
  [/^\$schema$/, "editors"],
];

test("every row changes a setting that egregore reads", async () => {
  const [machine, manifest] = [await schema("machine"), await schema("manifest")];
  const isRead = (keys: Set<string>, key: string) => Boolean(named(keys, key)) || [...keys].some(name => name.startsWith(`${key}[]`));

  const unread = [
    ...drawn(null).filter(([, key]) => !isRead(machine, key) && !isRead(manifest, key)),
    ...drawn(APP).filter(([on, key]) => !isRead(on === "computer" ? machine : manifest, key)),
  ];

  expect(unread).toEqual([]);
});

test("every setting that egregore reads has a row, or is listed with the place that has it", async () => {
  const rows = [...drawn(null), ...drawn(APP)].map(([, key]) => key);
  const keys = [...await schema("machine"), ...await schema("manifest")].filter(key => !key.startsWith("defaults."));

  const missing = keys.filter(key => !rows.some(row => named(new Set([key]), row)) && !ELSEWHERE.some(([pattern]) => pattern.test(key)));

  expect(missing).toEqual([]);
});

const openIds = (v: Values) => openQuestions(v, APP).map(({ id }) => id);
const questionOf = (id: string) => QUESTIONS.find(question => question.id === id)!;
const choose = (v: Values, id: string, label: string, said: object[] = []) =>
  answer(v, APP, questionOf(id), questionOf(id).choices(v, APP).findIndex(([name]) => name === label), said);

test("Setup asks its six questions in order, and none about a project that sets everything", () => {
  const set = { "tracker.kind": file("github"), "pickup.unfiltered": file(true), "labels.priority": file(["high", "low"]), "spec.enabled": file(false), "review.auto_merge": file("off"), "snags.target": file("ledger") };

  expect(openIds(values())).toEqual(["tracker", "filter", "priorities", "spec", "merging", "snags"]);
  expect(openIds(values(set))).toEqual([]);
});

test("a setting from Global is settled, and one that only egregore gives is not", () => {
  const v = values({ "spec.enabled": { value: true, source: "defaults" }, "review.auto_merge": fallback("off"), "snags.target": fallback("tracker"), "tracker.kind": fallback("github"), "labels.priority": fallback(["p0"]) });

  expect(openIds(v)).toEqual(["tracker", "filter", "priorities", "merging", "snags"]);
});

test("egregore's default assignees leave the filter open, and each answer closes it", () => {
  for (const [label] of questionOf("filter").choices(values(), APP)) {
    const v = values({ "pickup.assignee": fallback(["@none"]) });
    expect(openIds(v)).toContain("filter");

    choose(v, "filter", label);

    expect(openIds(v)).not.toContain("filter");
  }
});

test("a project on Linear keeps the priorities of Linear and is not asked about them", () => {
  const v = values();

  choose(v, "tracker", "Linear");
  choose(v, "filter", "The top two priorities");

  expect(openIds(v)).toEqual(["spec", "merging", "snags"]);
  expect(v.value(APP, ["pickup", "priority"])).toEqual(["Urgent", "High"]);
});

test("keeping the priorities writes them down, as the question showed them", () => {
  const v = values({ "labels.priority": fallback(["p0", "p1", "p2", "p3"]) });

  const [said] = choose(v, "priorities", "Keep them");

  expect(said).toMatchObject({ id: "priorities", text: "Your priorities are p0, p1, p2, p3. Keep them?", label: "Keep them" });
  expect(v.changes()).toEqual([{ path: MANIFEST, key: ["labels", "priority"], value: ["p0", "p1", "p2", "p3"] }]);
});

test("new priorities rename the ones in the filter, drafted or in the file", () => {
  const drafted = values();
  choose(drafted, "filter", "The top two priorities");
  choose(drafted, "priorities", "Urgent, soon, later");
  const written = values({ "pickup.priority": file(["p0"]) });
  choose(written, "priorities", "Urgent, soon, later");

  expect(drafted.value(APP, ["pickup", "priority"])).toEqual(["urgent", "soon"]);
  expect(written.value(APP, ["pickup", "priority"])).toEqual(["urgent"]);
});

test("new priorities rename the ones in every setting of the project, and a position past the end gets the last one", () => {
  const settings = { "pickup.priority": file(["p0", "p2", "p3"]), "snags.repair_priority": file("p1"), "snags.improvement_priority": file("p3"), "review.thorough_priorities": file([" P0"]) };
  const v = values(settings);

  choose(v, "priorities", "Urgent, soon, later");

  const named = Object.keys(settings).map(key => v.value(APP, steps(key)));
  expect(named).toEqual([["urgent", "later"], "soon", "later", ["urgent"]]);
});

test("new priorities write no setting that the project does not set", () => {
  const v = values({ "snags.repair_priority": fallback("p1"), "review.thorough_priorities": { value: ["p0"], source: "defaults" } });

  choose(v, "priorities", "Urgent, soon, later");

  expect(v.changes().map(({ key }) => dotted(key))).toEqual(["labels.priority"]);
});

test("an answer stands until its setting has another value, and also after new priorities rename what it chose", () => {
  const v = values();
  const labels = (said: { label: string }[]) => standing(v, APP, said).map(({ label }) => label);
  const first = choose(v, "filter", "Only the top priority", choose(v, "tracker", "GitHub"));
  const said = choose(v, "priorities", "Urgent, soon, later", first);
  expect(labels(said)).toEqual(["GitHub", "Only the top priority", "Urgent, soon, later"]);

  v.set(APP, ["tracker", "kind"], "gitlab");
  expect(labels(said)).toEqual(["Only the top priority", "Urgent, soon, later"]);

  const later = choose(v, "spec", "Yes", said);
  expect(labels(later)).toEqual(["Only the top priority", "Urgent, soon, later", "Yes"]);

  v.discard();
  v.set(APP, ["tracker", "kind"], "gitlab");
  expect(labels(later)).toEqual([]);
});

test("whatever the answers are, each closes its question, none is asked twice, and each writes a setting that egregore reads", async () => {
  const manifest = await schema("manifest");
  const walk = (choices: number[]) => {
    const v = values();
    const seen: string[] = [];
    for (const index of choices) {
      const [question] = openQuestions(v, APP);
      if (!question) break;
      if (index >= question.choices(v, APP).length) return;
      seen.push(answer(v, APP, question, index, []).at(-1)!.id);
      expect(openIds(v)).not.toContain(question.id);
    }
    expect(openIds(v)).toEqual([]);
    expect(new Set(seen).size).toBe(seen.length);
    for (const change of v.changes()) expect(named(manifest, dotted(change.key))).toBeDefined();
  };

  const most = Math.max(...QUESTIONS.map(question => question.choices(values(), APP).length));
  for (let n = 0; n < most ** QUESTIONS.length; n++) walk(QUESTIONS.map((_, i) => Math.floor(n / most ** i) % most));
});

test("Setup asks again after a discard", () => {
  const v = values();
  choose(v, "tracker", "GitHub");
  choose(v, "filter", "Everything");

  v.discard();

  expect(openIds(v)).toEqual(QUESTIONS.map(({ id }) => id));
});

test("the agent gets the open questions alone, with the answers that the panel offers", () => {
  const v = values({ "tracker.kind": file("github"), "pickup.unfiltered": file(true), "labels.priority": file(["p0"]), "snags.target": file("ledger") });

  expect(asked(v, APP)).toEqual([
    { id: "spec", question: "Should an agent write a spec before anyone writes code?", answers: ["Yes", "No"] },
    { id: "merging", question: "When a change passes review triage, should I merge it?", answers: ["Squash it", "Leave it to me"] },
  ]);
});

test("a project's file that egregore cannot read is told apart from one that sets nothing", () => {
  const unread = values({ "forge.kind": fallback(null), "tracker.kind": fallback(null) });

  expect(unread.isRead(APP)).toBe(false);
  expect(values({ "forge.kind": fallback("github") }).isRead(APP)).toBe(true);
});

test("a failure of egregore reads as its reason alone", () => {
  const reason = (stderr: string) => failureReason({ code: 1, stderr });

  expect(reason("The agent runs without limits.\nError: Configuration error: No harness is set up.\n")).toBe("No harness is set up.");
  expect(reason("Error: claude did not answer: error: 429")).toBe("claude did not answer: error: 429");
  expect(reason("unrecognized subcommand")).toBe("unrecognized subcommand");
  expect(reason("")).toBe("egregore ended with exit code 1.");
});
