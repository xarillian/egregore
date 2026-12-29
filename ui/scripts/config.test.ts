import { expect, test } from "bun:test";
import { groups, pages, rowsOf, search } from "../defaults/mods/config/settings.js";
import { STEPS, arrows, counts, nameOf } from "../defaults/mods/config/steps.js";
import { Values, commandText, dotted, moved, steps, withLevel, words } from "../defaults/mods/config/values.js";

const APP = "acme/app";
const CONFIG = "/config.toml";
const MANIFEST = "/app/.agents/egregore.toml";
const file = (value: unknown) => ({ value, source: "file", allowed: [] });
const fallback = (value: unknown) => ({ value, source: "egregore", allowed: [] });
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
  expect(words(commandText(["sh", "-c", "cargo test"]))).toEqual(["sh", "-c", "cargo test"]);
});

test("each issue is counted at one step, by the first rule that matches", () => {
  const work = [
    issue("queued"), issue("queued", [{ name: "not_ready", waits_on: "operator" }]), issue("spec"), issue("spec_review"), issue("implementation"),
    issue("pull_request", [{ name: "fixing_ci", waits_on: "agent" }]), issue("pull_request", [{ name: "ci_repair_delay" }]),
    issue("pull_request", [{ name: "resolving_conflict", waits_on: "agent" }]), issue("pull_request", [{ name: "answering_review", waits_on: "agent" }]),
    issue("pull_request", [{ name: "held_by_review_triage", waits_on: "operator" }]), issue("pull_request", [{ name: "review_triage" }]),
    issue("pull_request", [{ name: "merge" }]), issue("pull_request", [{ name: "ci" }]), issue("pull_request", [{ name: "of_a_later_egregore" }]),
    issue("merged"), issue("queued", [], "acme/other"),
  ];

  expect(counts(work, APP)).toEqual({
    queue: 1, backlog: 1, spec: 1, specreview: 1, build: 1, cirepair: 2, conflict: 1, fix: 1, yours: 1, review: 1, merge: 1, ci: 2, merged: 1,
  });
});

test("the steps that a setting turns off are off", () => {
  const off = (settings: object) => STEPS.filter(step => step.isOff(values(settings), APP)).map(step => step.id);

  expect(off({})).toEqual(["spec", "specreview", "merge"]);
  expect(off({ "spec.enabled": file(true), "review.auto_merge": file("squash") })).toEqual([]);
  expect(off({ "spec.enabled": file(true), "review.auto_merge": file("squash"), "classifier.backend": file("none"), "ci.max_repair_attempts": file(0) })).toEqual(["issues", "cirepair"]);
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
