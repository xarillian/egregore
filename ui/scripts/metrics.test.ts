import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { Database } from "bun:sqlite";
import { access, mkdir, mkdtemp, readFile, readdir, rm, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { colorOf, colorsOn } from "../defaults/mods/metrics/colors.js";
import { WorkNames, short, word } from "../defaults/mods/metrics/labels.js";
import { result } from "../defaults/mods/metrics/result.js";
import { SHAPE, daysBefore, scale, shape, sinceOf } from "../defaults/mods/metrics/shape.js";
import { PUBLISHED, TABLES, TYPES, canSplit, seriesSql, settle, sqlOf } from "../defaults/mods/metrics/sql.js";
import { Element, contrast, element, find, texts } from "./test-support.ts";

const SHIPPED = new URL("../defaults/mods/metrics/", import.meta.url).pathname;
const TODAY = "2026-03-03";
const db = new Database(":memory:");
type Answer = { columns: string[]; rows: any[][]; cut_short: boolean };
type Query = { sql: string; since?: string; project?: string };

// ---------- The published tables, with rows for two projects over ten weeks ----------

const PROJECTS = ["acme", "zeta"];
const AGENTS = ["implementation", "spec", "aeon", "ci-repair", "archon:fuzzing", "outside", "bespoke", "other"];
const HARNESSES = ["claude", "antigravity", "pi"];
const pick = (of: any[], n: number) => of[n % of.length];
const issueOf = (n: number) => n % 5 ? `${pick(PROJECTS, n)}#${n % 4 + 1}` : null;

function factsOf(table: string, n: number): Record<string, unknown> {
  const [project, day] = [pick(PROJECTS, n), daysBefore(TODAY, n * 7 % 70)];
  const all: Record<string, unknown> = {
    day, project, issue: issueOf(n), agent: pick(AGENTS, n), harness: pick(HARNESSES, n), model: `model-${n % 3}`,
    skill: n % 11 ? `skill-${n % 6}` : null, tool: n % 13 ? pick(["Bash", "Read", "Edit"], n) : null, uses: n % 4 + 1,
    requests: n + 1, input: n * 3, cache_read: n * 40, cache_write: n * 2, output: n * n + 7, sessions: 1, calls: n % 9, succeeded: 0, failed: 0,
    review: pick(["issue_triage", "review_triage", "spec_review"], n), result: pick(["ready", "success", "approved", "denied", "action_required"], n), reviews: 2,
    answered_by: pick(["operator", "aeon"], n), answer: pick(["approve", "refuse", "choice"], n), answers: n % 3 + 1, minutes: n % 50,
    kind: pick(["repair", "improvement"], n), snags: 1, state: "merged",
  };
  if (table === "issues") return { ...all, issue: `${project}#${n % 4 + 1}`, title: `It's issue ${n}` };
  if (table === "pull_requests") return { ...all, pull_request: `${project}#${100 + n}`, title: n % 2 ? `Pull ${n}` : null };
  if (table === "skills") return { skill: n < 6 ? `skill-${n}` : "socratic" };
  return all;
}

const COUNTS: Record<string, number> = { issues: 8, pull_requests: 9, skills: 7 };
for (const [table, columns] of Object.entries(PUBLISHED)) {
  db.run(`create table ${table} (${columns.join(", ")})`);
  const insert = db.prepare(`insert into ${table} values (${columns.map(() => "?").join(", ")})`);
  for (let n = 0; n < (COUNTS[table] ?? 200); n++) {
    const facts = factsOf(table, n);
    insert.run(...columns.map(column => (facts[column] ?? null) as any));
  }
}

function ask({ sql, since = "", project }: Query): Answer {
  const statement = db.query(sql);
  const given: Record<string, string | null> = {};
  if (/:since\b/.test(sql)) given[":since"] = since;
  if (/:project\b/.test(sql)) given[":project"] = project ?? null;
  const rows = statement.values(given as any) as any[][];
  return { columns: statement.columnNames, rows: rows.slice(0, 2000), cut_short: rows.length > 2000 };
}
const lookUp = (query: Query) => {
  try { return ask(query); } catch (error) { return { error: (error as Error).message }; }
};
const all = { since: null, project: null, today: TODAY, projectName: null };
const drawn = (chart: object, filters = {}, answers: (query: Query) => any = lookUp) => result({ id: "c", title: "", wide: false, ...chart }, { ...all, ...filters }, answers);

const queries = Object.entries(TABLES).flatMap(([table, { by, measures }]: any) => Object.keys(measures).flatMap(measure =>
  by.flatMap((name: string) => [undefined, ...canSplit(table, name)].map(split => ({ table, measure, by: name, ...(split ? { split } : {}) })))));

// ---------- The queries ----------

test("the tables that the page names are the ones that the window declares", async () => {
  const declared = await readFile(new URL("../defaults/egregore.d.ts", import.meta.url), "utf8");
  const body = /interface MetricsTables \{\n([\s\S]*?)\n\}/.exec(declared)![1];
  const tables = [...body.matchAll(/^  (\w+): \{\n([\s\S]*?)^  \};/gm)].map(([, table, columns]) => [table, [...columns.matchAll(/^    (\w+):/gm)].map(([, name]) => name)]);

  expect(Object.fromEntries(tables)).toEqual(PUBLISHED);
});

test("each query of the menus gives the sums of the rows of its range and project", () => {
  let compared = 0;
  for (const range of [7, 30, 0]) for (const project of [null, "acme"]) for (const query of queries) {
    const since = sinceOf(range, TODAY);
    const { rows } = ask({ sql: sqlOf(query), since: since ?? undefined, project: project ?? undefined });
    const keys = [query.by, query.split].filter(Boolean) as string[];
    const sums = new Map<string, Record<string, number>>();
    for (let n = 0; n < 200; n++) {
      const facts = factsOf(query.table, n) as any;
      if (query.measure === "cached" && ["bespoke", "outside"].includes(facts.agent)) facts.agent = "other";
      if (facts.day < (since ?? "") || (project && facts.project !== project) || keys.some(key => facts[key] === null)) continue;
      const key = JSON.stringify(keys.map(name => facts[name]));
      const sum = sums.get(key) ?? {};
      for (const name of ["uses", "output", "input", "cache_read", "cache_write", "requests", "sessions", "calls", "reviews", "answers", "minutes", "snags"]) sum[name] = (sum[name] ?? 0) + facts[name];
      sums.set(key, sum);
    }
    const read = (s: any) => s.input + s.cache_read + s.cache_write;
    const value = (s: any) => query.measure === "cached" ? read(s) ? 100 * s.cache_read / read(s) : null : query.measure === "input" ? read(s) : query.measure === "minutes" ? s.minutes / s.answers : s[query.measure];
    const found = new Map(rows.map(row => [JSON.stringify(row.slice(0, -1)), row.at(-1)]));
    if (query.by === "skill" && !query.split) for (const [skill] of ask({ sql: "select skill from skills" }).rows) if (!sums.has(JSON.stringify([skill]))) sums.set(JSON.stringify([skill]), { uses: 0 });

    expect(found.size).toBe(sums.size);
    for (const [key, sum] of sums) value(sum) === null ? expect(found.get(key)).toBeNull() : expect(found.get(key)).toBeCloseTo(value(sum), 6);
    compared++;
  }
  expect(compared).toBe(6 * queries.length);
});

test("a range of 7 or 30 days includes today and goes over the change of a month", () => {
  expect(sinceOf(7, TODAY)).toBe("2026-02-25");
  expect(sinceOf(30, TODAY)).toBe("2026-02-02");
  expect(sinceOf(0, TODAY)).toBeNull();
});

test("every chart type can draw what settle leaves of every table", () => {
  for (const type of Object.keys(TYPES)) for (const table of Object.keys(TABLES)) {
    const query = settle({ table, measure: "gone", by: "gone", split: "gone" }, type);
    const found = drawn({ type, query });

    expect(found.error).toBeNull();
    expect(found.shaped).not.toBeNull();
    if (type === "grid") expect(query.split).toBeDefined();
    if (type === "number") expect(query.by).toBeUndefined();
  }
});

test("an unused skill is listed with no uses", () => {
  const { shaped } = drawn({ type: "bars", query: { table: "skill_uses", measure: "uses", by: "skill" } });

  expect(shaped.list.at(-1)).toMatchObject({ key: "socratic", value: 0 });
});

test("a list of skills without any use and a grid of zeros say that nothing is recorded", () => {
  const skills = { type: "bars", query: { table: "skill_uses", measure: "uses", by: "skill" } };

  expect(drawn(skills, { since: "2027-01-01" }).reason).toBe("Nothing recorded for this project and time.");
  expect(drawn({ type: "grid", query: "select 'a' as agent, 'b' as skill, 0 as uses" }).reason).toBe("Nothing recorded.");
});

// ---------- What a chart draws ----------

test("a filter keeps the order and the colors of the series, and Other holds the sum of the rest", () => {
  const query = { table: "tokens", measure: "output", by: "day", split: "agent" };
  const [wide, narrow] = [drawn({ type: "columns", query }), drawn({ type: "columns", query }, { since: "2026-03-01", project: "acme" })];
  const total = ask({ sql: "select sum(output) from tokens" }).rows[0][0];

  expect(wide.shaped.names).toHaveLength(5);
  expect(wide.shaped.names.at(-1)).toMatchObject({ label: "Other", hue: "x" });
  expect(narrow.shaped.names).toEqual(wide.shaped.names);
  expect(wide.shaped.list.reduce((sum: number, { parts }: any) => sum + parts.reduce((a: number, b: number) => a + b, 0), 0)).toBe(total);
});

test("a ratio with a split takes its whole and its Other from queries of their own", () => {
  const query = { table: "tokens", measure: "cached", by: "harness", split: "agent" };
  const { shaped } = drawn({ type: "line", query });
  const whole = new Map(ask({ sql: sqlOf({ ...query, split: undefined }) }).rows as any);

  expect(shaped.names.at(-1).label).toBe("Other");
  for (const { key, value, parts } of shaped.list) {
    expect(value).toBeCloseTo(whole.get(key) as number, 6);
    expect(parts.every((part: number) => part >= 0 && part <= 100)).toBe(true);
  }
});

test("a chart draws without its colors, its whole, or its titles when only those queries fail", () => {
  for (const by of ["issue", "harness"]) {
    const query = { table: "tokens", measure: "cached", by, split: "agent" };
    const found = drawn({ type: "line", query }, {}, asked => asked.sql === sqlOf(query) ? lookUp(asked) : { error: "no" });

    expect(found.isReady).toBe(true);
    expect(found.error).toBeNull();
    expect(found.shaped.list.length).toBeGreaterThan(0);
  }
});

test("columns and lines fill the days without rows up to today, and bars do not", () => {
  const answer = { columns: ["day", "n"], rows: [["2026-02-26", 1], ["2026-02-28", 2]], cut_short: false };
  const days = (type: string) => shape(answer, { type, query: "own" }, { today: TODAY }).list.map(({ key }: any) => key);

  expect(days("columns")).toEqual(["2026-02-26", "2026-02-27", "2026-02-28", "2026-03-01", "2026-03-02", "2026-03-03"]);
  expect(days("line")).toEqual(days("columns"));
  expect(days("bars")).toEqual(["2026-02-26", "2026-02-28"]);
});

test("a check that says success counts with a spec that was approved", () => {
  const { shaped } = drawn({ type: "grid", query: { table: "reviews", measure: "reviews", by: "review", split: "result" } });
  const labels = shaped.names.map(({ label }: any) => label);

  expect(new Set(labels).size).toBe(labels.length);
  expect(labels).toContain("Approved");
});

test("a chart without rows says what is missing", () => {
  const none = () => ({ columns: ["day", "n"], rows: [], cut_short: false });
  const missing = (filters: object) => drawn({ type: "columns", query: "own" }, filters, none).reason;

  expect(missing({ since: "2026-03-01", project: "acme", projectName: "acme" })).toBe("Nothing recorded for this project and time.");
  expect(missing({ project: "acme", projectName: "acme" })).toBe("Nothing recorded for acme.");
  expect(missing({})).toBe("Nothing recorded.");
  expect(drawn({ type: "number", query: { table: "tokens", measure: "output" } }, { since: "2027-01-01" }).reason).toBe("Nothing recorded for this project and time.");
});

test("columns that do not fit the chart type say what to select", () => {
  const fits = (type: string, sql: string) => drawn({ type, query: sql }).error;

  for (const type of ["bars", "columns", "line", "number"]) expect(fits(type, "select agent from tokens")).toBe(SHAPE[type]);
  expect(fits("grid", "select agent, sum(output) from tokens group by 1")).toBe(SHAPE.grid);
  expect(fits("table", "select agent from tokens")).toBeNull();
});

test("shape and the numbers of a chart hold for any answer", () => {
  let seed = 7;
  const random = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
  const value = () => [null, 0, -3, 0.25, 1e12, "", "x", "other", "2026-02-30", "2026-03-01", "acme#1", "constructor"][random(12)];
  const names = ["day", "agent", "issue", "project", "result", "n", "sum(x)"];
  for (let round = 0; round < 4000; round++) {
    const width = 1 + random(4);
    const answer = { columns: Array.from({ length: width }, () => names[random(names.length)]), rows: Array.from({ length: random(8) }, () => Array.from({ length: width }, value)), cut_short: random(2) === 1 };
    for (const type of Object.keys(TYPES)) {
      const found = shape(answer, { type, query: "own" }, { today: TODAY });

      const numbers = [found.total, ...(found.list ?? []).flatMap(({ value, parts }: any) => [value, ...parts])].filter(n => n !== undefined);
      expect(numbers.every(Number.isFinite)).toBe(true);
      expect(found.reason ?? found.list ?? found.rows ?? found.total).toBeDefined();
      const axis = scale(Math.max(0, ...numbers));
      expect(Number.isFinite(axis.top) && axis.top > 0 && axis.ticks.length < 12).toBe(true);
    }
  }
});

// ---------- Words and colors ----------

const OUTSIDE = "Bespoke or non-egregore";

test("the agents outside the factory are one bar and one series, with the sum or the ratio of all of them", () => {
  const isOutside = "agent in ('bespoke', 'outside', 'other')";
  const total = (value: string) => ask({ sql: `select ${value} from tokens where ${isOutside}` }).rows[0][0];
  const cached = "100.0 * sum(cache_read) / sum(input + cache_read + cache_write)";

  for (const [measure, value] of [["output", "sum(output)"], ["cached", cached]]) {
    const { shaped } = drawn({ type: "bars", query: { table: "tokens", measure, by: "agent" } });
    const found = shaped.list.filter(({ key }: any) => word("agent", key) === OUTSIDE);
    expect(found).toHaveLength(1);
    expect(found[0].value).toBeCloseTo(total(value), 6);
  }
  for (const measure of ["output", "cached"]) {
    const { shaped } = drawn({ type: "grid", query: { table: "tokens", measure, by: "harness", split: "agent" } });
    expect(shaped.names.filter(({ label }: any) => label === OUTSIDE)).toHaveLength(1);
  }
});

test("the values of the tables have words, and an unknown one is shown as it is", () => {
  expect(["bespoke", "outside", "other", "archon:fuzzing", "new-role"].map(value => word("agent", value))).toEqual([OUTSIDE, OUTSIDE, OUTSIDE, "fuzzing", "new-role"]);
  expect([word("harness", "claude"), word("project", "other"), word("day", "2026-12-20"), word("model", null)]).toEqual(["Claude Code", "Other", "Dec 20", "Not recorded"]);
  expect(word("agent", "constructor")).toBe("constructor");
});

test("issues drop their project only when all of them share it", () => {
  const titles = new Map([["acme/app#7", "Fix it"]]);

  expect(new WorkNames(["acme/app#7", "acme/app/OPS-7"], titles).long("acme/app#7")).toBe("#7 Fix it");
  expect(new WorkNames(["acme/app/OPS-7"]).short("acme/app/OPS-7")).toBe("OPS-7");
  expect(new WorkNames(["acme#7", "zeta#7"]).short("acme#7")).toBe("acme#7");
});

test("a number is printed in few characters", () => {
  expect([0, 7, 1.24, 12.5, 6478, 56_100, 999_999, 1_840_000, 240_000_000].map(short)).toEqual(["0", "7", "1.2", "13", "6,478", "56k", "1M", "1.8M", "240M"]);
});

test("each named series stands out from the page and each cell's text from its cell, in both themes", async () => {
  for (const theme of ["light", "dark"]) {
    const ground = JSON.parse(await readFile(new URL(`../defaults/themes/egregore-${theme}.json`, import.meta.url), "utf8")).background;
    const colors = colorsOn(ground);

    for (const hue of [0, 1, 2, 3]) expect(contrast(colorOf(colors, hue), ground)).toBeGreaterThanOrEqual(3);
    // The design has 4.39 for the third step of the light theme.
    for (const [cell, ink] of colors.heat) expect(contrast(cell, ink)).toBeGreaterThanOrEqual(4.35);
  }
});

// ---------- The page, on a fake window ----------

let home: string;
let clock: number;
let page: any;
let asked: (Query & { settle: (answer?: Answer | Error) => void })[];
let sleeping: { until: number; wake: () => void }[];
let notices: any[];
let state: { running: boolean };
let isHeld: boolean;
let drawing: boolean;
const store = new Map<string, string>();

const path = () => new Proxy({}, { get: (_target, key) => key === "build" ? () => ({}) : (...args: any[]) => {
  for (const arg of args.flat()) if (/NaN|Infinity|undefined/.test(String(arg))) throw new Error(`path ${String(key)}: ${arg}`);
  return path();
} });
class Box {
  on: Record<string, any> = {};
  text: string;
  isReleased = false;
  constructor({ value = "" }: any = {}) { this.text = value; }
  value() { return this.text; }
  set_value(text: string) { this.text = text; }
  set_auto_grow() {}
  focus() {}
  release() { this.isReleased = true; }
}
const boxes = { new: (options: any) => {
  if (drawing) throw new Error("a draw makes no text box");
  const box: any = new Box(options);
  const listeners = box.on;
  box.on = (event: string, handler: any) => { listeners[event] = handler; };
  box.type = (text: string) => { box.text = text; listeners.change({}, cx); };
  box.submit = () => listeners.submit({}, cx);
  return box;
} };
const cx: any = {
  notify() { if (drawing) throw new Error("a draw asks for no draw"); redraws++; },
  spawn(work: any) { if (drawing) throw new Error("a draw starts no task"); running.push(Promise.resolve(work(cx))); },
  sleep: (ms: number) => new Promise<void>(wake => sleeping.push({ until: clock + ms, wake })),
  focus_handle() { if (drawing) throw new Error("a draw makes no focus handle"); return { focus() {}, is_focused: () => false, release() {} }; },
  stop_propagation() {},
};
let redraws = 0;
// A file whose text comes late, as it was when the page asked for it.
let slow: { file: string; released: Promise<void> } | null = null;
let running: Promise<unknown>[] = [];
const exists = (file: string) => access(file).then(() => true, () => false);
const read = (file: string) => readFile(file, "utf8").catch(() => null);

mock.module("gpui-kit", () => ({ View: class {}, div: element, svg: element, PathBuilder: { stroke: path } }));
mock.module("gpui-base", () => ({
  h_flex: element, v_flex: element, ScrollHandle: { new: () => ({ scroll_to_item() {} }) }, InputState: boxes, TextareaState: boxes,
  Input: { new: element }, Textarea: { new: element },
  Popup: { new: (_id: string, trigger: any) => {
    const el: any = element().child(trigger);
    const popup: any = new Proxy(el, { get: (_target, key) => key === "nodes" || key === "calls" ? el[key] : (...args: any[]) => { el[key === "content" ? "child" : key](...args); return popup; } });
    return popup;
  } },
  v_virtual_list: (_id: string, count: number, _size: number, _key: any, render: any) => element().children(render({ start: 0, end: count })),
}));
mock.module("fs/promises", () => ({ exists, mkdir, readdir, unlink }));
mock.module("herdr", () => ({
  appHome: () => home, checking: () => false, focused: () => ({ tab: 1 }), panes: () => [{ mod: "metrics", tab: 1 }], window: () => ({ visible: true }),
  nextCommand: () => new Promise(() => {}), notify: (notice: any) => notices.push(notice), settings: () => ({ zoom: 1 }),
  theme: () => new Proxy({ background: "#f5f2e8" }, { get: (target: any, key) => target[key] ?? `theme.${String(key)}` }),
  readTextFile: async (file: string) => {
    const text = await read(file);
    if (slow && file.endsWith(slow.file)) await slow.released;
    return text;
  },
  writeTextFile: async (file: string, text: string, expected: string | null) => {
    if (await read(file) !== expected) throw new Error("The file changed on disk.\nRead it again.");
    await mkdir(dirname(file), { recursive: true });
    await writeFile(file, text);
  },
  watchFolder: () => Object.assign(new Promise(() => {}), { cancel() {} }),
}));
mock.module("egregore", () => ({
  daemon: () => state, setFloatClearance() {},
  queryMetrics: (sql: string, { since, project }: any) => new Promise((resolve, reject) => {
    const query = { sql, since, project };
    const settle = (answer?: Answer | Error) => {
      try {
        if (answer instanceof Error) throw answer;
        resolve(answer ?? ask(query));
      } catch (error) { reject(error); }
    };
    asked.push({ ...query, settle });
    if (!isHeld) settle();
  }),
}));
(globalThis as any).localStorage = { getItem: (key: string) => store.get(key) ?? null, setItem: (key: string, value: string) => store.set(key, value) };
(globalThis as any).window = { paint_path: element };
// The build copies this file into the folder of the mod.
const divider = await import("../defaults/mods/inbox/divider.js");
mock.module("../defaults/mods/metrics/divider.js", () => divider);
const { default: Metrics } = await import("../defaults/mods/metrics/main.js");
const { Dashboards, fileName, parse } = await import("../defaults/mods/metrics/dashboards.js");
const { Queries } = await import("../defaults/mods/metrics/queries.js");

// Lets the tasks run that wait for files and answers.
const settled = async () => { for (let n = 0; n < 40; n++) await new Promise(resolve => setTimeout(resolve, 0)); };
async function pass(ms: number) {
  clock += ms;
  const due = sleeping.filter(({ until }) => until <= clock);
  sleeping = sleeping.filter(({ until }) => until > clock);
  for (const { wake } of due) wake();
  await settled();
}
function draw() {
  drawing = true;
  try { return page.render(cx); } finally { drawing = false; }
}
const shown = () => texts(draw()).join(" ");
async function press(id: string) {
  const el = find(draw(), id);
  if (!el?.calls.on_click) throw new Error(`${id} cannot be pressed. ${shown().slice(0, 400)}`);
  el.calls.on_click[0]({}, cx);
  await settled();
}
async function choose(id: string, value: string) {
  find(draw(), id).calls.on_mouse_down[1]({}, cx);
  const at = page.controls.menu.options.findIndex(([option]: any) => option === value);
  if (at < 0) throw new Error(`${id} has no ${value}`);
  page.controls.pick(at, cx);
  await settled();
}
const chartNamed = (title: string) => find(draw(), page.drawn.find((chart: any) => chart.title === title).id);
const put = async (file: string, text: string) => { await mkdir(dirname(join(home, file)), { recursive: true }); await writeFile(join(home, file), text); };
const saved = async (file: string) => JSON.parse(await readFile(join(home, file), "utf8"));

async function start() {
  page = new Metrics();
  page.init({}, cx);
  await settled();
}

const realNow = Date.now;
beforeEach(async () => {
  home = await mkdtemp(join(tmpdir(), "metrics-"));
  await mkdir(join(home, "mods/metrics/dashboards"), { recursive: true });
  for (const file of ["mod.json", "dashboards/usage.json", "dashboards/issues.json", "dashboards/skills.json"]) await writeFile(join(home, "mods/metrics", file), await readFile(join(SHIPPED, file)));
  clock = new Date(2026, 2, 3, 12).getTime();
  Date.now = () => clock;
  [asked, sleeping, notices, state, isHeld, redraws, running] = [[], [], [], { running: true }, false, 0, []];
  store.clear();
  slow = null;
});
afterEach(async () => {
  Date.now = realNow;
  await rm(home, { recursive: true, force: true });
});

const named = (charts: any[]) => charts.map(({ title, type, wide }) => [title, type, wide]);

test("the shipped dashboards hold the charts of the design, in order", async () => {
  await start();

  expect(page.dashboards.list.map(({ name, charts }: any) => [name, named(charts)])).toEqual([
    ["Usage", [["Tokens written", "number", false], ["Share of tokens read from cache", "number", false], ["Tokens written per day", "columns", true], ["Tokens written by model", "bars", false], ["Tokens written by agent", "bars", false]]],
    ["Issues", [["Tokens written per issue", "bars", true], ["Review results", "grid", false], ["Minutes to answer", "bars", false]]],
    ["Skills", [["Uses of each skill", "bars", false], ["Skill uses per day", "columns", false], ["Which agents use which skills", "grid", true]]],
  ]);
  expect(page.dashboard.name).toBe("Usage");
});

test("every shipped chart draws its values, and issues show their titles", async () => {
  await start();
  expect(shown()).not.toContain("Tokens are recorded since");
  await press("range-0");
  const usage = shown();
  await press("dashboard-metrics/issues.json");
  const issues = shown();
  await press("dashboard-metrics/skills.json");
  const skills = shown();

  expect(usage).toContain("Bespoke or non-egregore");
  expect(usage).toContain("Tokens are recorded since Dec");
  expect(issues).toMatch(/#1 It's issue/);
  expect(issues).toContain("You");
  expect(texts(chartNamed("Uses of each skill")).join(" ")).toMatch(/socratic 0/);
  for (const text of [usage, issues, skills]) expect(text).not.toMatch(/NaN|undefined|Infinity|null/);
});

test("the range and the project reach every query, and stay for the next start", async () => {
  await start();
  await press("range-7");
  await choose("metrics-project", "zeta");
  const from = asked.length;
  await press("dashboard-metrics/issues.json");
  const filtered = asked.slice(from).filter(({ sql }) => sql.includes(":since"));
  await start();

  expect(filtered.length).toBeGreaterThan(2);
  expect(filtered.every(({ since, project }) => since === "2026-02-25" && project === "zeta")).toBe(true);
  expect([page.range, page.project, page.dashboard.name]).toEqual([7, "zeta", "Issues"]);
});

test("a draw asks nothing, and equal answers after five minutes draw nothing again", async () => {
  await start();
  await pass(2000);
  const before = asked.length;
  shown();
  expect(asked.length).toBe(before);
  const shownBefore = [...page.shown.values()];
  await pass(5 * 60_000);

  expect(asked.length).toBeGreaterThan(before + 5);
  expect([...page.shown.values()]).toEqual(shownBefore);
  expect([...page.shown.values()].every((entry, i) => entry === shownBefore[i])).toBe(true);
});

test("one query is with the daemon at a time, and a late answer does not replace a newer one", async () => {
  isHeld = true;
  await start();
  expect(asked).toHaveLength(1);

  await press("range-7");
  asked[0].settle({ columns: ["output"], rows: [[111]], cut_short: false });
  await settled();
  expect(shown()).not.toContain("111");
  expect(asked).toHaveLength(2);
  expect(asked[1].since).toBe("2026-02-25");
  asked[1].settle({ columns: ["output"], rows: [[222]], cut_short: false });
  await settled();
  expect(shown()).toContain("222");

  await press("range-30");
  expect(shown()).toContain("111");
});

test("a failed query shows the first line of its reason in its chart, and the others are drawn", async () => {
  const text = JSON.stringify({ name: "Mine", charts: [{ title: "Wrong", type: "bars", query: "select nope\nfrom tokens" }, { title: "Right", type: "number", query: { table: "sessions", measure: "sessions" } }] });
  await put("dashboards/mine.json", text);
  store.set("dashboard", "mine.json");
  await start();

  expect(texts(chartNamed("Wrong")).join(" ")).toMatch(/no such column: nope/);
  expect(texts(chartNamed("Right")).join(" ")).toBe("Right 100");
});

test("a failed query is asked again when the person changes what the page shows or the draft", async () => {
  await start();
  await press("add-chart");
  isHeld = true;
  await choose("metrics-project", "acme");
  for (let n = asked.length - 1; asked[n]; n++) { asked[n].settle(new Error("It ran longer than 5 seconds.")); await settled(); }
  expect(find(draw(), "metrics-save").calls.on_click).toBeUndefined();

  isHeld = false;
  await press("metrics-wide");
  expect(find(draw(), "metrics-save").calls.on_click).toBeDefined();
});

test("an error of a read goes away with the next read that works", async () => {
  await start();
  const read = page.dashboards.read;
  page.dashboards.read = () => Promise.reject(new Error("The folder is gone."));
  await page.reread(cx);
  expect(shown()).toContain("The folder is gone.");

  page.dashboards.read = read;
  await page.reread(cx);
  await settled();
  expect(shown()).not.toContain("The folder is gone.");
});

test("the charts are asked again when the daemon comes back", async () => {
  isHeld = true;
  state = { running: false };
  await start();
  for (let n = 0; n < 40 && asked[n]; n++) { asked[n].settle(new Error("No daemon runs.")); await settled(); }
  await pass(2000);
  expect(shown()).toContain("No daemon runs.");

  isHeld = false;
  state = { running: true };
  await pass(2000);
  expect(shown()).not.toContain("No daemon runs.");
});

test("a dashboard of a mod is listed, a person's copy takes its place, and the copy of a missing mod is not shown", async () => {
  const text = (name: string) => JSON.stringify({ name, order: 15, charts: [] });
  await put("mods/other/dashboards/team.json", text("Team"));
  await start();
  expect(page.dashboards.list.map(({ name }: any) => name)).toEqual(["Usage", "Team", "Issues", "Skills"]);

  await put("dashboards/other/team.json", text("My team"));
  await put("dashboards/gone/lost.json", text("Lost"));
  await page.reread(cx);
  expect(page.dashboards.list.map(({ name }: any) => name)).toEqual(["Usage", "My team", "Issues", "Skills"]);
});

test("a clone of this page adds no second set of its dashboards", async () => {
  await put("mods/metrics-edited/mod.json", JSON.stringify({ page: { name: "Metrics" } }));
  await put("mods/metrics-edited/dashboards/usage.json", JSON.stringify({ name: "Usage", charts: [] }));
  await start();

  expect(page.dashboards.list.map(({ name }: any) => name)).toEqual(["Usage", "Issues", "Skills"]);
});

test("a file that cannot be read keeps its tab, says what is wrong, hides no other, and is never written", async () => {
  await put("dashboards/bad.json", "{ nope");
  await put("dashboards/odd.json", JSON.stringify({ name: "Odd", charts: [{ title: "Pie", type: "pie", query: "select 1" }] }));
  store.set("dashboard", "bad.json");
  await start();
  const said = shown();

  expect(page.dashboards.list.map(({ name }: any) => name)).toEqual(["Usage", "Issues", "Skills", "bad", "odd"]);
  expect(said).toMatch(/dashboards\/bad\.json can't be read\. It is not JSON/);
  expect(find(draw(), "add-chart").calls.on_click).toBeUndefined();
  expect(page.dashboards.save(page.dashboard, [])).rejects.toThrow("can't be read");
  await press("dashboard-odd.json");
  expect(shown()).toContain('"Pie" has the unknown type "pie"');
  expect(await readFile(join(home, "dashboards/bad.json"), "utf8")).toBe("{ nope");
});

test("a copy that cannot be read offers the original again", async () => {
  await put("dashboards/metrics/usage.json", "{ nope");
  await start();
  expect(shown()).toMatch(/usage\.json can't be read/);
  await press("remove-dashboard");

  expect(await exists(join(home, "dashboards/metrics/usage.json"))).toBe(false);
  expect(page.drawn[0].title).toBe("Tokens written");
});

test("what is wrong in a dashboard is named", () => {
  const chart = (query: unknown) => () => parse(JSON.stringify({ name: "A", charts: [{ type: "bars", query }] }));

  expect(chart({ table: "nope", measure: "x" })).toThrow('unknown table "nope"');
  expect(chart({ table: "tokens", measure: "x" })).toThrow('unknown measure "x"');
  expect(chart({ table: "tokens", measure: "output", by: "x" })).toThrow('unknown `by` "x"');
  expect(chart(null)).toThrow("no `query`");
  expect(() => parse("[]")).toThrow("object");
  expect(() => parse('{ "charts": [] }')).toThrow("`name`");
  expect(() => parse('{ "name": "A" }')).toThrow("`charts`");
});

test("a dashboard's file has a plain name that is not taken", () => {
  expect(fileName("My Team!", [])).toBe("my-team.json");
  expect(fileName("Mine", ["mine.json", "mine-2.json"])).toBe("mine-3.json");
  expect(fileName("日本", [])).toBe("dashboard.json");
});

// ---------- Editing ----------

const editor = () => page.editor;

test("a chart is added with the menus, and undo takes it out again", async () => {
  await start();
  await press("dashboard-metrics/issues.json");
  await press("add-chart");
  await press("metrics-type-bars");
  await choose("metrics-table", "tool_calls");
  await choose("metrics-by", "agent");
  await choose("metrics-split", "harness");
  editor().title.type("Calls by agent");
  expect(editor().sql.text).toMatch(/^select agent, harness, sum\(calls\) as calls\nfrom tool_calls/);
  await press("metrics-save");

  const copy = "dashboards/metrics/issues.json";
  expect((await saved(copy)).charts.at(-1)).toEqual({ title: "Calls by agent", type: "bars", query: { table: "tool_calls", measure: "calls", by: "agent", split: "harness" } });
  expect(shown()).toContain("Added Calls by agent");
  expect(shown()).toContain("Restore the original");
  await press("metrics-undo");
  expect(await exists(join(home, copy))).toBe(false);
  expect(page.drawn).toHaveLength(3);
});

test("the undo bar goes after eight seconds, and a newer change takes its place", async () => {
  await start();
  await press("add-dashboard");
  page.naming.type("Mine");
  page.naming.submit();
  await settled();
  expect(shown()).toContain("Added Mine");
  await pass(5000);
  await press("remove-dashboard");
  expect(shown()).toContain("Removed Mine");
  await pass(5000);
  expect(find(draw(), "metrics-undo")).toBeDefined();
  await press("metrics-undo");
  expect(page.dashboard.name).toBe("Mine");
  await press("remove-dashboard");
  await pass(8000);

  expect(find(draw(), "metrics-undo")).toBeUndefined();
});

test("removing and saving a chart can be undone, and restoring deletes the copy", async () => {
  await start();
  const first = page.drawn[0];
  await press(`edit-${first.id}`);
  await press("metrics-remove");
  expect(page.drawn).toHaveLength(4);
  await press("metrics-undo");
  expect(page.drawn).toHaveLength(5);

  await press(`edit-${page.drawn[0].id}`);
  editor().title.type("Written");
  await press("metrics-save");
  expect((await saved("dashboards/metrics/usage.json")).charts[0].title).toBe("Written");
  await press("remove-dashboard");
  expect(await exists(join(home, "dashboards/metrics/usage.json"))).toBe(false);
  expect(page.drawn[0].title).toBe("Tokens written");
});

test("cancel closes the editor and leaves the chart and its file as they were", async () => {
  await start();
  const { id, title } = page.drawn[0];
  await press(`edit-${id}`);
  editor().title.type("My draft");

  await press("metrics-cancel");

  expect(editor()).toBeNull();
  expect(page.drawn[0]).toMatchObject({ id, title });
  expect(shown()).not.toContain("My draft");
  expect(await exists(join(home, "dashboards/metrics/usage.json"))).toBe(false);
});

test("undo keeps the draft of another chart, and closes the editor of the chart that it puts back", async () => {
  await start();
  await press(`edit-${page.drawn[0].id}`);
  editor().title.type("Written");
  await press("metrics-save");
  const next = page.drawn[1];
  await press(`edit-${next.id}`);
  editor().title.type("My draft");
  await press("metrics-undo");
  expect(page.drawn[0].title).toBe("Tokens written");
  expect(editor().chart).toMatchObject({ id: next.id, title: "My draft" });

  await press("metrics-save");
  await press(`edit-${page.drawn[1].id}`);
  await press("metrics-undo");
  expect(editor()).toBeNull();
});

test("SQL that the menus would write stays a query of the menus, and other text does not", async () => {
  await start();
  await press("add-chart");
  const generated = editor().sql.text;
  editor().sql.type(`${generated} limit 3`);
  expect(find(draw(), "metrics-by")).toBeUndefined();
  editor().sql.type(generated);
  expect(find(draw(), "metrics-by")).toBeDefined();
  expect(typeof editor().chart.query).toBe("object");

  editor().sql.type("select 1");
  await press("metrics-use-menus");
  expect(editor().sql.text).toBe(generated);
});

test("typing asks once, for the last text, after a pause", async () => {
  await start();
  await press("add-chart");
  const before = asked.length;
  for (const text of ["select 1", "select 12", "select 'a', 123"]) { editor().sql.type(text); await pass(100); }
  expect(asked.length).toBe(before);
  await pass(400);

  expect(asked.slice(before).map(({ sql }) => sql)).toEqual(["select 'a', 123"]);
});

test("a wrong query keeps the last chart, says why, and cannot be saved", async () => {
  await start();
  await press("add-chart");
  const box = editor().sql;
  const title = "New chart";
  const before = texts(chartNamed(title)).join(" ");
  box.type("select nope");
  expect(find(draw(), "metrics-save").calls.on_click).toBeUndefined();
  await pass(400);

  expect(texts(chartNamed(title)).join(" ")).toBe(before);
  expect(texts(find(draw(), "metrics-error")).join("")).toMatch(/no such column: nope/);
  expect(find(draw(), "metrics-save").calls.on_click).toBeUndefined();
  expect(editor().sql).toBe(box);
  box.type("select agent, sum(output) as output from tokens group by 1");
  await pass(400);
  expect(find(draw(), "metrics-save").calls.on_click).toBeDefined();
});

test("a save over a file that changed is refused, and the draft stays", async () => {
  await put("dashboards/mine.json", JSON.stringify({ name: "Mine", charts: [] }));
  store.set("dashboard", "mine.json");
  await start();
  await press("add-chart");
  editor().title.type("My draft");
  const theirs = JSON.stringify({ name: "Theirs", charts: [] });
  await put("dashboards/mine.json", theirs);
  await press("metrics-save");

  expect(editor().chart.title).toBe("My draft");
  expect(texts(find(draw(), "metrics-error")).join("")).toBe("The file changed on disk.");
  expect(await readFile(join(home, "dashboards/mine.json"), "utf8")).toBe(theirs);
  expect(page.dashboard.name).toBe("Theirs");
  await press("metrics-save");
  expect(await saved("dashboards/mine.json")).toMatchObject({ name: "Theirs", charts: [{ title: "My draft" }] });
});

test("a query of a person's own draws as each chart type, and joins work", async () => {
  await start();
  await press("add-chart");
  editor().sql.type("select p.pull_request, sum(t.output) as tokens from pull_requests p join tokens t on t.issue = p.issue where t.day >= :since group by 1 order by 2 desc");
  await pass(400);
  await press("metrics-type-bars");
  expect(texts(chartNamed("New chart")).join(" ")).toMatch(/#1\d\d Pull/);

  editor().sql.type("select day, harness, sum(output) from tokens where day >= :since group by 1, 2");
  await pass(400);
  const { id } = editor().chart;
  for (const [type, part] of [["line", "line"], ["grid", "grid"], ["columns", "columns"], ["table", "table"], ["bars", "bars"]]) {
    await press(`metrics-type-${type}`);
    expect(find(draw(), `${part}-${id}`)).toBeDefined();
  }
});

test("a grid of many rows and columns draws the first ones and says how many the table has", async () => {
  await start();
  await press("add-chart");
  editor().sql.type("with recursive n(i) as (select 10 union all select i + 1 from n where i < 49) select 'r' || a.i, 'c' || b.i, 1 from n a, n b");
  await pass(400);
  await press("metrics-type-grid");
  const said = texts(chartNamed("New chart"));

  expect(said.filter(text => /^r\d\d$/.test(text))).toHaveLength(30);
  expect(said.filter(text => /^c\d\d$/.test(text))).toHaveLength(16);
  expect(said).toContain("10 more rows and 24 more columns in the table");
});

test("every chart but a number can be shown as a table", async () => {
  await start();
  const charts = page.drawn.filter(({ type }: any) => type !== "number");
  for (const { id } of charts) {
    await press(`as-table-${id}`);
    expect(find(draw(), `table-${id}`)).toBeDefined();
  }
  expect(find(draw(), `as-table-${page.drawn[0].id}`)).toBeUndefined();
});

test("a split chart has a legend in the order of its parts, and each mark says its name and values", async () => {
  await start();
  const chart = page.drawn.find(({ title }: any) => title === "Tokens written per day");
  const legend = texts(find(draw(), `legend-${chart.id}`));
  const { shaped } = page.shown.get(chart.id).found;
  const day = shaped.list.find(({ value }: any) => value > 0).key;
  const mark = find(draw(), `mark-${chart.id}:${day}`);

  expect(legend).toEqual(shaped.names.map(({ label }: any) => label));
  expect(mark.calls.accessibility_label[0]).toMatch(/^[A-Z][a-z]{2} \d+: [\d.,kM]+ (Claude Code|Antigravity|pi)/);
  mark.calls.on_hover[0](true, cx);
  expect(texts(find(draw(), "metrics-tip")).length).toBeGreaterThan(2);
  mark.calls.on_hover[0](false, cx);
  expect(find(draw(), "metrics-tip")).toBeUndefined();
});

test("an answer that was cut short says so", async () => {
  await put("dashboards/mine.json", JSON.stringify({ name: "Mine", charts: [{ title: "Many", type: "table", query: "with recursive n(i) as (select 1 union all select i + 1 from n where i < 2100) select i from n" }] }));
  store.set("dashboard", "mine.json");
  await start();

  expect(shown()).toContain("Only the first 2,000 rows are shown.");
});

test("bars by day show the newest days, and columns by another name show the first ones", async () => {
  const days = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 28) select printf('2026-02-%02d', i) as day, i as n from n";
  const names = "with recursive n(i) as (select 1 union all select i + 1 from n where i < 40) select 'skill-' || i as skill, 50 - i as n from n";
  await put("dashboards/mine.json", JSON.stringify({ name: "Mine", charts: [{ title: "Days", type: "bars", query: days }, { title: "Names", type: "columns", query: names }] }));
  store.set("dashboard", "mine.json");
  await start();

  const text = texts(chartNamed("Days")).join(" ");
  expect(text).toContain("Feb 28");
  expect(text).not.toContain("Feb 12 ");
  expect(text).toContain("12 more in the table");
  expect(texts(chartNamed("Names")).join(" ")).toContain("24 more in the table");
});

test("a day that a cut answer lacks is not drawn as zero", () => {
  const answer = { columns: ["day", "n"], rows: [["2026-02-01", 1], ["2026-02-03", 2]], cut_short: true };
  const daysOf = (query: any) => shape(answer, { type: "columns", query }, { today: "2026-02-05" }).list.map(({ key }: any) => key);

  expect(daysOf("select day, n from x")).toEqual(["2026-02-01", "2026-02-03"]);
  expect(daysOf({ table: "tokens", measure: "output", by: "day" })).toHaveLength(5);
});

test("a chart shown as a table cannot be saved with a query that its type cannot draw", async () => {
  await start();
  await press("add-chart");
  editor().sql.type("select agent, sum(output) as output from tokens group by 1");
  await pass(400);
  await press(`as-table-${editor().chart.id}`);
  expect(find(draw(), `table-${editor().chart.id}`)).toBeDefined();
  editor().sql.type("select day from tokens");
  await pass(400);

  expect(find(draw(), "metrics-save").calls.on_click).toBeUndefined();
  expect(texts(find(draw(), "metrics-error")).join("")).toBe(SHAPE.columns);
});

test("a draft whose chart or dashboard another program changed cannot be saved or removed", async () => {
  const mine = (title: string) => JSON.stringify({ name: "Mine", charts: [{ title, type: "number", query: { table: "tokens", measure: "output" } }] });
  for (const change of [() => put("dashboards/mine.json", mine("Theirs")), () => unlink(join(home, "dashboards/mine.json"))]) {
    await put("dashboards/mine.json", mine("Mine"));
    store.set("dashboard", "mine.json");
    await start();
    await press(`edit-${page.drawn[0].id}`);
    await change();
    await page.reread(cx);

    expect(texts(find(draw(), "metrics-error")).join("")).toMatch(/^Another program changed or removed this chart/);
    expect(find(draw(), "metrics-save").calls.on_click).toBeUndefined();
    expect(find(draw(), "metrics-remove")).toBeUndefined();
  }
  expect(page.drawn).toHaveLength(5);
});

test("a save closes only the editor that it came from", async () => {
  await start();
  await press(`edit-${page.drawn[0].id}`);
  editor().title.type("Written");
  const next = page.drawn[1];
  find(draw(), "metrics-save").calls.on_click[0]({}, cx);
  find(draw(), `edit-${next.id}`).calls.on_click[0]({}, cx);
  await settled();

  expect((await saved("dashboards/metrics/usage.json")).charts[0].title).toBe("Written");
  expect(editor().chart.id).toBe(next.id);
  expect(editor().isLost).toBe(false);
});

test("a slow read that began before a dashboard was added does not take it away again", async () => {
  await put("dashboards/mine.json", JSON.stringify({ name: "Mine", charts: [] }));
  await start();
  const { promise, resolve: release } = Promise.withResolvers<void>();
  slow = { file: "dashboards/mine.json", released: promise };
  page.reread(cx);
  await settled();
  slow = null;
  await press("add-dashboard");
  page.naming.type("Added");
  await press("dashboard-name-add");
  release();
  await settled();

  expect(page.dashboard.name).toBe("Added");
  await press("add-chart");
  await press("metrics-save");
  expect((await saved("dashboards/added.json")).charts).toHaveLength(1);
});

test("a dashboard can be removed as soon as a save closes its editor", async () => {
  await put("dashboards/mine.json", JSON.stringify({ name: "Mine", charts: [] }));
  store.set("dashboard", "mine.json");
  await start();
  await press("add-chart");
  const { promise, resolve: release } = Promise.withResolvers<void>();
  slow = { file: "dashboards/mine.json", released: promise };
  await press("metrics-save");
  expect(find(draw(), "metrics-editor")).toBeDefined();
  expect(find(draw(), "metrics-undo")).toBeUndefined();
  slow = null;
  release();
  await settled();
  expect(find(draw(), "metrics-editor")).toBeUndefined();
  await press("remove-dashboard");

  expect(notices).toEqual([]);
  expect(await exists(join(home, "dashboards/mine.json"))).toBe(false);
});

// The shell names an element without an id by its place in the draw. When an answer changes that place between a press
// and its release, each element inside it loses the click.
test("each element around a button that needs an identity has an id", async () => {
  const NEEDS_IDENTITY = ["role", "tooltip", "tab_index", "aria_selected", "track_focus", "focus", "active", "on_click", "on_hover", "on_key_down", "on_key_up", "on_mouse_down", "on_mouse_up", "on_size_change", "overflow_y_scroll", "overflow_x_scroll"];
  const around = (node: any, above: any[] = []): any[] => typeof node !== "object" || !node ? [] :
    [...(node.calls.on_click ? above : []), ...node.nodes.flatMap((child: any) => around(child, [...above, node]))];
  await start();
  await press("add-dashboard");
  page.edit(page.drawn[2], false);

  const unnamed = around(draw()).filter(({ calls }) => !calls.id && NEEDS_IDENTITY.some(name => name in calls));
  expect(unnamed.map(({ calls }) => Object.keys(calls))).toEqual([]);
});

test("a dashboard is named in the header, and the form closes with Cancel, the plus, and another dashboard", async () => {
  await start();
  for (const close of ["dashboard-name-cancel", "add-dashboard", "dashboard-metrics/skills.json"]) {
    await press("add-dashboard");
    expect(find(draw(), "dashboard-name-form")).toBeDefined();
    await press(close);
    expect(find(draw(), "dashboard-name-form")).toBeUndefined();
  }
  await press("add-dashboard");
  expect(find(draw(), "dashboard-name-add").calls.on_click).toBeUndefined();
  page.naming.type("Mine");
  await press("dashboard-name-add");

  expect(await saved("dashboards/mine.json")).toEqual({ name: "Mine", order: 40, charts: [] });
  expect(shown()).toContain("This dashboard has no charts.");
});

test("each table draws as each chart type in the editor", async () => {
  await start();
  await press("add-chart");
  for (const type of Object.keys(TYPES)) for (const table of Object.keys(TABLES)) {
    await press(`metrics-type-${type}`);
    await choose("metrics-table", table);
    const text = texts(chartNamed("New chart")).join(" ");
    expect(text).not.toMatch(/NaN|undefined|Infinity/);
    expect(text.length).toBeGreaterThan("New chart ".length);
    expect(editor().error).toBeNull();
  }
});
