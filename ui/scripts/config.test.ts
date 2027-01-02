import { expect, test } from "bun:test";
import { DEFAULT_JEV, HARNESSES, groups, harnessCells, missingReviewers, pageWarning, pages, pairName, reviewerCells, rowsOf, ruleRows, search, slotCells } from "../defaults/mods/config/settings.js";
import { STEPS, acts, arrows, counts, nameOf, promptsOf } from "../defaults/mods/config/steps.js";
import { DEFAULTED, Values, commandText, dotted, moved, placeholderName, steps, withLevel, words } from "../defaults/mods/config/values.js";
import { KEYS } from "../defaults/mods/home/conditions.js";
import { named, schema, source } from "./test-support";

const APP = "acme/app";
const CONFIG = "/config.toml";
const MANIFEST = "/app/.agents/egregore.toml";
const file = (value: unknown) => ({ value, source: "file" });
const fallback = (value: unknown) => ({ value, source: "egregore" });
const place = (project: string | null, path: string, settings: object) => ({
  project, root: project && "/app", path, error: null, warning: null, settings, ci: null, rules: [], documents: [], lists: [], templates: [], issue_templates: null, placeholders: { path: `${path}.ftl`, texts: {}, error: null }, skills: [], commands: [], servers: [], archons: [],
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

test("a new issue template has a name that its forge can list, and no name is used twice", () => {
  const added = (kind: string) => {
    const v = new Values();
    const issue_templates = { folder: "/app/templates", files: [{ path: "/app/templates/Bug.md", name: "Bug", text: "" }] };
    v.load({ places: [place(null, CONFIG, {}), { ...place(APP, MANIFEST, { "forge.kind": file(kind) }), issue_templates }], error: null });
    return { v, path: v.addIssueTemplate(APP, "Crash: on start") };
  };

  const [github, gitlab] = [added("github"), added("gitlab")];

  expect(github.path).toBe("/app/templates/Crash-on-start.md");
  expect(github.v.text(github.path)).toStartWith('---\nname: "Crash: on start"\nabout: "Crash: on start"\n---\n');
  expect(gitlab.v.text(gitlab.path)).toStartWith("# ");
  expect(["bug", "Crash on start", "?!", "Idea"].map(name => github.v.refusedIssueTemplate(APP, name))).toEqual(["This name is taken.", "This name is taken.", "Use at least one letter or number.", null]);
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

test("a project's placeholders are its own with the draft on top, and a change back leaves none", () => {
  const v = values();
  const { placeholders } = v.livePlace(APP);
  placeholders.texts = { team: "Platform", site: "Here" };

  v.setPlaceholder(APP, "team", "Core");
  v.setPlaceholder(APP, "site", null);
  v.setPlaceholder(APP, "desk", "");
  const drafted = v.placeholders(APP);
  v.setPlaceholder(APP, "team", "Platform");

  expect(drafted).toEqual([{ name: "desk", text: "", isChanged: true }, { name: "team", text: "Core", isChanged: true }]);
  expect(v.changes()).toEqual([{ path: placeholders.path, key: ["site"], value: null }, { path: placeholders.path, key: ["desk"], value: "" }]);
  expect(v.placeholders(null)).toEqual([]);
});

test("a placeholder name strips surrounding spaces before stripping template braces", () => {
  expect(["team", "{{team}}", "  {{team}}  ", "  {{ team }}  ", "  {{}}  ", "   "].map(placeholderName))
    .toEqual(["team", "team", "team", "team", "", ""]);
});

test("a threshold stays between its neighbours", () => {
  const levels = [{ at_least: 0.8, result: "pass" }, { at_least: 0.5, result: "warn" }, { at_least: 0, result: "fail" }];
  const tight = [{ at_least: 0.02, result: "pass" }, { at_least: 0.01, result: "warn" }, { at_least: 0, result: "fail" }];

  expect(moved(levels, 0, 0.1)[0].at_least).toBe(0.51);
  expect(moved(levels, 1, 0.95)[1].at_least).toBe(0.79);
  expect(moved(levels, 1, -1)[1].at_least).toBe(0.01);
  expect(moved(levels, 0, 2)[0].at_least).toBe(1);
  expect(moved(tight, 1, 0.05)).toEqual(tight);
});

test("a new threshold goes below the last one above zero", () => {
  const levels = withLevel([{ at_least: 0.8, result: "pass" }, { at_least: 0, result: "fail" }], "warn");
  const atTwo = withLevel([{ at_least: 0.02, result: "pass" }, { at_least: 0, result: "fail" }], "warn");
  const atOne = withLevel([{ at_least: 0.01, result: "pass" }, { at_least: 0, result: "fail" }], "warn");

  expect(levels.map(level => level.at_least)).toEqual([0.8, 0.6, 0]);
  expect(atTwo.map(level => level.at_least)).toEqual([0.02, 0.01, 0]);
  expect(atOne.map(level => level.at_least)).toEqual([0.01, 0]);
});

test("a command keeps the words that quotes hold together", () => {
  expect(words('sh -c "cargo test"')).toEqual(["sh", "-c", "cargo test"]);
  expect(words("sh -c 'cargo \"test\"'")).toEqual(["sh", "-c", 'cargo "test"']);
  expect(words('a"b c"d "" e\\ f')).toEqual(["ab cd", "", "e f"]);
});

test("each issue is counted at one step, by the first rule that matches", () => {
  const work = [
    issue("queued"), issue("queued", [{ name: "not_ready", waits_on: "operator" }]), issue("queued", [{ name: "under_specified", waits_on: "operator" }]), issue("queued", [{ name: "start_with_operator", waits_on: "operator" }]), issue("spec"), issue("spec_review"), issue("implementation"),
    issue("pull_request", [{ name: "fixing_ci", waits_on: "agent" }]), issue("pull_request", [{ name: "ci_repair_delay" }]),
    issue("pull_request", [{ name: "resolving_conflict", waits_on: "agent" }]), issue("pull_request", [{ name: "answering_review", waits_on: "agent" }]),
    issue("pull_request", [{ name: "held_by_review_triage", waits_on: "operator" }]), issue("pull_request", [{ name: "review_triage" }]),
    issue("pull_request", [{ name: "merge" }]), issue("pull_request", [{ name: "paused_by_operator", waits_on: "operator" }]), issue("pull_request", [{ name: "ci" }]), issue("pull_request", [{ name: "of_a_later_egregore" }]),
    issue("spec", [{ name: "stalled_with_operator", waits_on: "operator" }]), issue("pull_request", [{ name: "stalled_with_operator", waits_on: "operator" }]),
    issue("implementation", [{ name: "reviewing_change", waits_on: "agent" }]), issue("implementation", [{ name: "review_with_operator", waits_on: "operator" }]), issue("implementation", [{ name: "reviewer_awaits_operator", waits_on: "operator" }]),
    issue("merged"), issue("queued", [], "acme/other"),
  ];

  expect(counts(work, APP)).toEqual({
    queue: 1, backlog: 2, issues: 1, spec: 1, specreview: 1, stall: 2, build: 1, adversarial: 3, cirepair: 2, conflict: 1, fix: 1, yours: 1, review: 1, merge: 1, ci: 3, merged: 1,
  });
});

test("the steps that a setting turns off are off", () => {
  const off = (settings: object) => STEPS.filter(step => step.isOff(values(settings), APP)).map(step => step.id);

  const on = { "spec.enabled": file(true), "adversarial_review.enabled": file(true), "review.auto_merge": file("squash") };

  expect(off({})).toEqual(["spec", "specreview", "adversarial", "merge"]);
  expect(off(on)).toEqual([]);
  expect(off({ ...on, "classifier.backend": file("none"), "ci.max_repair_attempts": file(0) })).toEqual(["issues", "conflict", "cirepair", "fix"]);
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

test("GitHub has a status for its backlog, and Linear has one for each step of an issue", () => {
  const names = (kind: string) => rowsOf(values({ "tracker.kind": file(kind) }), APP, pages(APP).find(page => page.id === "project")).map(row => row.name);

  expect(names("linear")).toEqual(expect.arrayContaining(["Backlog", "Status for ready issues"]));
  expect(names("github")).toContain("Backlog");
  expect(names("github")).not.toContain("Status for ready issues");
  expect(names("github")).toContain("Priorities, highest first");
  expect(names("gitlab")).toContain("Issues address");
  expect(names("forgejo")).toContain("Issues address");
  expect(names("github")).not.toContain("Issues address");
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

const QUEUE = ["queue"];
const inQueue = (v: Values) => v.changes().map(({ key, value }) => [dotted(key), value]);

test("a table is changed key by key, and only where it differs from the file", () => {
  const v = values({ "queue.labels": file(["agent"]), "queue.raw": file("sort:x"), "queue.priority": fallback(null) });

  v.setTable(APP, QUEUE, { labels: ["agent"], priority: ["p1"] });

  expect(inQueue(v)).toEqual([["queue.priority", ["p1"]], ["queue.raw", null]]);
  expect(v.table(APP, QUEUE)).toEqual({ labels: ["agent"], priority: ["p1"] });
});

test("a table put back to what the file says leaves no change", () => {
  const v = values({ "queue.labels": file(["agent"]) });
  v.setTable(APP, QUEUE, { labels: ["later"], creator: "bob" });

  v.setTable(APP, QUEUE, { labels: ["agent"] });

  expect(v.count()).toBe(0);
});

test("an empty table is removed whole, and a table that the file does not have leaves no change", () => {
  const [written, absent] = [values({ "queue.labels": file(["agent"]), "queue.raw": file("x") }), values()];
  for (const v of [written, absent]) {
    v.setTable(APP, QUEUE, { creator: "bob" });
    v.setTable(APP, QUEUE, {});
  }

  expect(inQueue(written)).toEqual([["queue", null]]);
  expect(written.table(APP, QUEUE)).toEqual({});
  expect(absent.count()).toBe(0);
});

test("a key set after the table was cleared does not bring the other keys back", () => {
  const v = values({ "queue.labels": file(["agent"]), "queue.raw": file("x") });
  v.setTable(APP, QUEUE, {});

  v.setTable(APP, QUEUE, { labels: ["agent"] });

  expect(v.table(APP, QUEUE)).toEqual({ labels: ["agent"] });
  expect(inQueue(v)).toEqual([["queue.raw", null]]);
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
  const shown = (target: string) => rowsOf(values({ "snags.file_issues": file(true), "snags.target": file(target), "labels.priority": file(["now", "soon", "later"]) }), APP, pages(APP).find(page => page.id === "snags"))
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

test("a drafted value is refused once someone else changes it, and not when they change another one", () => {
  const read = (settings: object) => ({ places: values(settings).live, error: null });
  const v = values({ "queue.labels": file(["agent"]), "queue.creator": file("bob") });
  v.setTable(APP, QUEUE, { labels: ["agent", "later"], creator: "bob" });

  v.load(read({ "queue.labels": file(["agent"]), "queue.creator": file("carol") }));
  const afterOther = v.refusals();
  v.load(read({ "queue.labels": file(["agent", "urgent"]), "queue.creator": file("carol") }));
  // A further change of the same list still replaces the old one.
  v.setTable(APP, QUEUE, { labels: ["agent", "later", "soon"], creator: "carol" });

  expect(afterOther).toEqual([]);
  expect(v.refusal(MANIFEST, ["queue", "labels"])).toContain("queue.labels in");
  expect(v.refusals()).toHaveLength(1);
});

test("a draft that the undo of a save brings back can be saved again", () => {
  const before = { "queue.labels": file(["agent"]) };
  const v = values(before);
  v.setTable(APP, QUEUE, { labels: ["later"] });
  const sent = new Map(v.draft);
  v.load({ places: values({ "queue.labels": file(["later"]) }).live, error: null });
  v.settle(sent);

  v.load({ places: values(before).live, error: null });
  v.restore(sent);

  expect(v.table(APP, QUEUE)).toEqual({ labels: ["later"] });
  expect(v.refusals()).toEqual([]);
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

test("a filter that someone else changed stays refused after its last condition goes, and after a new one", () => {
  const v = values({ "queue.labels": file(["agent"]) });
  v.setTable(APP, QUEUE, { labels: ["agent", "later"] });
  v.load({ places: values({ "queue.labels": file(["agent", "urgent"]) }).live, error: null });

  v.setTable(APP, QUEUE, {});
  const afterLast = v.refusal(MANIFEST, QUEUE);
  v.setTable(APP, QUEUE, { creator: "bob" });

  expect(afterLast).toContain("changed since you began to edit it");
  expect(v.refusal(MANIFEST, ["queue", "labels"])).toContain("changed since you began to edit it");
});

test("clearing the TOML of a setting after typing in it can be saved", () => {
  const settings = ["agents", "implementation", "claude", "settings"];
  const v = values({ [dotted(settings)]: file({ a: 1 }) });

  v.setToml(APP, settings, "a = 2");
  v.set(APP, settings, null);

  expect(v.changes()).toEqual([{ path: MANIFEST, key: settings, value: null }]);
  expect(v.refusals()).toEqual([]);
});

test("a value drafted during a save is refused once someone else changes it in a file that the save did not write", () => {
  const v = values({ "queue.labels": file(["agent"]) });
  v.set(null, ["undo_secs"], 9);
  const sent = new Map(v.draft);
  v.setTable(APP, QUEUE, { labels: ["later"] });

  v.load({ places: values({ "queue.labels": file(["urgent"]) }).live, error: null });
  v.settle(sent);

  expect(v.refusal(MANIFEST, ["queue", "labels"])).toContain("changed since you began to edit it");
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
    const row = pageRows(APP, "snags", { "snags.file_issues": file(true), ...manifest }).find(row => row.name === "Priority of an improvement");
    return row && [row.of.map(([name]) => name), row.def];
  };

  expect(priority({ "labels.priority": file(["now", "soon", "later"]) })).toEqual([["now", "soon", "later"], "later"]);
  expect(priority({ "snags.target": file("linear") })).toEqual([["Urgent", "High", "Medium", "Low"], "Medium"]);
  expect(priority({ "snags.target": file("ledger") })).toBeUndefined();
  expect(pageRows(APP, "snags", { "snags.file_issues": file(true), "snags.target": file("linear") }).every(row => row.help)).toBe(true);
});

test("snags ask where they go only once egregore files them as issues", () => {
  const off = rowNames(APP, "snags", { "snags.target": file("linear") });
  const on = rowNames(APP, "snags", { "snags.file_issues": file(true), "snags.target": file("linear") });

  expect(off).toEqual(["Post snags as issues"]);
  expect(on).toContain("Linear team");
});

test("every tracker that marks issues that are not ready lets the project name the mark", () => {
  const backlog = (kind: string) => pageRows(APP, "project", { "tracker.kind": file(kind) }).find(row => row.name === "Backlog")?.def;

  expect(["github", "gitlab", "linear", "forgejo"].map(backlog)).toEqual(["Backlog", "egregore:under-specified", "Todo", undefined]);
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

test("the page writes the tables that `[defaults]` takes under it, and no others", async () => {
  const { properties } = await source("schemas/machine.schema.json").json();

  expect([...DEFAULTED].sort()).toEqual(Object.keys(properties.defaults.properties).sort());
});

test("the page offers the version of Jev that egregore uses without a setting", async () => {
  const config = await source("crates/config/src/config/mod.rs").text();

  expect(config.match(/DEFAULT_JEV_MODEL: &str = "(.+)"/)?.[1]).toBe(DEFAULT_JEV);
});

const ADVERSARIAL_ON = { "adversarial_review.enabled": file(true) };
const slotsOn = (...harnesses: string[]) => Object.fromEntries(harnesses.map(harness => [`harnesses.${harness}.daytime_slots`, file(1)]));

test("adversarial review has only its switch while it is off", () => {
  for (const project of [null, APP]) {
    expect(rowNames(project, "adversarial")).toEqual(["Adversarial review"]);
  }
  expect(rowNames(APP, "adversarial", ADVERSARIAL_ON).slice(0, 7)).toEqual(["Adversarial review", "Reviewed by", "Reviews per change", "Steps", "Skills", "Instruction files", "MCP servers"]);
});

test("every harness has another harness as its reviewer and one review for each change", async () => {
  const { properties } = (await source("schemas/manifest.schema.json").json()).properties.adversarial_review;
  const byDefault = (author: string) => reviewerCells(values(), APP, author)[0].def;

  for (const [author] of HARNESSES) {
    expect(byDefault(author)).not.toBe(author);
    expect(byDefault(author)).toBe(properties[author].properties.by.default);
  }
  expect(pageRows(APP, "adversarial", ADVERSARIAL_ON).find(row => row.name === "Reviews per change")).toMatchObject({ def: properties.reviews.default, least: 1 });
});

test("the model menu offers the models of the reviewing harness", () => {
  const model = (by: string) => reviewerCells(values({ "adversarial_review.claude.by": file(by) }, { "harnesses.pi.default_model": file("kimi") }), APP, "claude")[1];

  expect(model("pi")).toMatchObject({ type: "model", from: "pi", falls: "kimi" });
  expect(model("claude")).toMatchObject({ type: "model", from: "claude" });
  expect(model("random").type).toBe("blank");
});

test("a project that names another reviewer does not show the model of global", () => {
  const defaults = (by: string) => ({ "adversarial_review.claude.by": { value: by, source: "defaults" }, "adversarial_review.claude.model": { value: "flash", source: "defaults" } });
  const v = values(defaults("antigravity"), { "defaults.adversarial_review.claude.by": file("antigravity"), "defaults.adversarial_review.claude.model": file("flash") });
  const shown = () => {
    const [, model] = reviewerCells(v, APP, "claude");
    return model.as(v.read(APP, model.key));
  };

  expect(shown()).toBe("flash");
  v.set(APP, ["adversarial_review", "claude", "by"], "pi");
  expect(shown()).toBeNull();
});

test("a reviewer without slots is named until the harness reviews its own changes", () => {
  const warnings = (manifest: object, ...harnesses: string[]) => missingReviewers(values(manifest, slotsOn(...harnesses)), APP);

  expect(warnings({}, "claude")).toEqual(["Antigravity cannot review changes by Claude Code yet, because Antigravity has no slots. Set them in Global, under Harnesses."]);
  expect(warnings({ "adversarial_review.claude.by": file("claude") }, "claude")).toEqual([]);
  expect(warnings({}, "claude", "antigravity")).toEqual([]);
});

test("a harness that no implementing agent runs on needs no reviewer", () => {
  const entry = (harness: string, slots: number) => ({ "role_slots[0].role": file("implementation"), "role_slots[0].harness": file(harness), "role_slots[0].nighttime_slots": file(slots) });
  const v = (harness: string, slots: number) => values({}, { ...slotsOn("claude", "pi"), ...entry(harness, slots) });

  expect(missingReviewers(v("pi", 1), APP)).toEqual([]);
  expect(missingReviewers(v("claude", 1), APP)).toHaveLength(1);
  expect(missingReviewers(v("claude", 0), APP)).toEqual([]);
});

test("random has no model and names each harness that it skips", () => {
  const row = (pairs: string[]) => pageRows(APP, "adversarial", { ...ADVERSARIAL_ON, "adversarial_review.pi.by": file("random"), "adversarial_review.random": file(pairs) }, slotsOn("claude"))
    .find(row => row.name === "Random picks from");

  expect(row(["claude:", "pi:kimi/latest"]).warning).toBe("Random skips pi until you give it slots in Global, under Harnesses.");
  expect(row(["claude:"]).warning).toBeNull();
  expect(["claude:", "pi:moonshotai/kimi-latest"].map(pairName)).toEqual(["Claude Code, default model", "pi, kimi-latest"]);
  expect(rowNames(APP, "adversarial", ADVERSARIAL_ON)).not.toContain("Random picks from");
});

test("a search finds the cells of the table of reviewers", () => {
  const found = search(values(ADVERSARIAL_ON), APP, "changes by pi").rows.flatMap(([, rows]) => rows.map(row => row.name));

  expect(found).toEqual(["Changes by pi, reviewed by", "Changes by pi, model"]);
});

// Configs that bring every conditional row onto a page.
const VARIANTS = [
  {}, { "tracker.kind": "linear", "forge.kind": "gitlab", "snags.file_issues": true, "snags.target": "github", "classifier.backend": "harness", "lint.backend": "harness", "spec.enabled": true, "adversarial_review.enabled": true },
  { "tracker.kind": "forgejo", "snags.file_issues": true, "snags.target": "linear", "classifier.backend": "jev", "lint.backend": "jev", "adversarial_review.enabled": true, "adversarial_review.pi.by": "random" }, { "lint.backend": "local", "classifier.backend": "local" },
];
const MACHINE = { identity: file("servitor"), "decision.models.big.path": file("/big"), "strata.local.serve": file([]), "review.passes.claude": fallback(["/code-review medium"]) };

function drawn(project: string | null) {
  const keys = new Set<string>();
  for (const variant of VARIANTS) for (const [harness] of HARNESSES) {
    const v = values({ ...Object.fromEntries(Object.entries(variant).map(([key, value]) => [key, file(value)])), "review.passes.claude": fallback(["/code-review medium"]) }, MACHINE);
    const slot = { index: 0, fields: { role: "spec", harness } };
    const rows = pages(project).flatMap(page => rowsOf(v, project, page, { harness }));
    const cells = project === null ? [...harnessCells(harness), ...slotCells(v, slot)] : [];
    if (rows.some(row => row.type === "reviewers")) cells.push(...reviewerCells(v, project, harness));
    for (const row of [...rows, ...cells]) if (row.key.length && !["head", "named", "tabs", "blank"].includes(row.type)) keys.add(`${row.on === "computer" ? "computer" : ""}:${dotted(row.key)}`);
  }
  // The Filter panel on Home draws the rows of `[queue]`.
  if (project !== null) for (const key of KEYS) keys.add(`:queue.${key}`);
  return [...keys].map(key => key.split(/:(.*)/s).slice(0, 2));
}

// Settings that no row draws, with where the operator finds each.
const ELSEWHERE: [RegExp, string][] = [
  [/^(aeon|archons)\./, "the Archons page"],
  [/^projects\.<name>\.archons\./, "the Archons page, which writes the approval with the archon"],
  [/^notify\.herdr\./, "the Archons page, because it points Herdr at the terminal of the aeon"],
  [/^role_slots\[\]\.mode$/, "the Archons page, because only the aeon and the archons take one"],
  [/^role_slots\[\]\.role$/, "Harnesses, where Add harness sets it"],
  [/^agents\.<name>\.commands$/, "the table of the Commands page"],
  [/^projects\.<name>\.agents\.<name>\.(skills|exclude_skills|commands)$/, "the tables of the Skills and Commands pages"],
  [/^projects\.<name>\.agents\./, "the machine config file alone: the page draws the agents of Global and of the project's own file"],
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
