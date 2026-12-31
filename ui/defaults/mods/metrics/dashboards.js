// The files that hold the dashboards: those that mods ship, a person's copies of them, and a person's own.
import { exists, mkdir, readdir, unlink } from "fs/promises";
import { appHome, readTextFile, watchFolder, writeTextFile } from "herdr";
import { FIRST_QUERY, TABLES, TYPES, settle } from "./sql.js";

const LAST = 100;
// The name of this mod's folder, also in a clone, where each path below names the clone.
export const MOD = "mods/metrics/".split("/")[1];

const wrong = reason => { throw new Error(reason); };
const listed = names => Object.keys(names).join(", ");

function queryOf(query, type, name) {
  if (typeof query === "string") return query;
  if (typeof query !== "object" || query === null) wrong(`${name} has no \`query\`.`);
  const { table, measure, by, split } = query;
  if (!Object.hasOwn(TABLES, table)) wrong(`${name} has the unknown table "${table}". The tables are ${listed(TABLES)}.`);
  const { measures, by: columns } = TABLES[table];
  if (!Object.hasOwn(measures, measure)) wrong(`${name} has the unknown measure "${measure}". The measures of ${table} are ${listed(measures)}.`);
  for (const [key, column] of [["by", by], ["split", split]]) {
    if (column !== undefined && column !== null && !columns.includes(column)) wrong(`${name} has the unknown \`${key}\` "${column}". ${table} has ${columns.join(", ")}.`);
  }
  return settle(query, type);
}

function chartOf(chart, i) {
  if (typeof chart !== "object" || chart === null) wrong(`Chart ${i + 1} is not an object.`);
  const { title = "", type, wide = false, query } = chart;
  if (typeof title !== "string") wrong(`Chart ${i + 1} has a \`title\` that is not text.`);
  const name = title ? `"${title}"` : `Chart ${i + 1}`;
  if (!Object.hasOwn(TYPES, type)) wrong(`${name} has the unknown type "${type}". The types are ${listed(TYPES)}.`);
  return { ...chart, title, type, wide: wide === true, query: queryOf(query, type, name) };
}

// Returns the dashboard that `text` holds, or throws what is wrong with it.
export function parse(text) {
  let read;
  try {
    read = JSON.parse(text);
  } catch (error) {
    wrong(`It is not JSON: ${error.message}`);
  }
  if (typeof read !== "object" || read === null || Array.isArray(read)) wrong("It does not hold an object.");
  if (typeof read.name !== "string" || !read.name.trim()) wrong("It has no `name`.");
  if (read.order !== undefined && !Number.isFinite(read.order)) wrong("Its `order` is not a number.");
  if (!Array.isArray(read.charts)) wrong("It has no list of `charts`.");
  return { ...read, charts: read.charts.map(chartOf) };
}

const plain = ({ id: _id, wide, ...chart }) => ({ ...chart, ...(wide ? { wide } : {}) });

const textFor = (content, charts) => `${JSON.stringify({ ...content, charts: charts.map(plain) }, null, 2)}\n`;

// Gives each chart the id of an equal chart in `before`, so that a new read of a file keeps what the page shows for it.
let lastId = 0;
function withIds(charts, before = []) {
  const left = before.map(chart => [JSON.stringify(plain(chart)), chart.id]);
  return charts.map(chart => {
    const at = left.findIndex(([text]) => text === JSON.stringify(plain(chart)));
    return { ...chart, id: at < 0 ? `chart-${++lastId}` : left.splice(at, 1)[0][1] };
  });
}

export const newChart = () => ({ id: `chart-${++lastId}`, title: "New chart", type: "columns", wide: false, query: { ...FIRST_QUERY } });

// A file name for a dashboard called `name` that is not one of `taken`.
export function fileName(name, taken) {
  const base = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "dashboard";
  let file = `${base}.json`;
  for (let n = 2; taken.includes(file); n++) file = `${base}-${n}.json`;
  return file;
}

async function filesIn(folder, isWanted) {
  if (!await exists(folder)) return [];
  return (await readdir(folder)).filter(name => !name.startsWith(".") && isWanted(name)).sort();
}
const jsonIn = folder => filesIn(folder, name => name.endsWith(".json"));

export class Dashboards {
  constructor() {
    this.list = [];
    this.root = `${appHome()}/dashboards`;
    this.mods = `${appHome()}/mods`;
    this.watched = new Map();
    // Settles when the last read or write ends.
    this.last = Promise.resolve();
  }

  // Whether `mod` takes the place of this page or is replaced by it, as a clone that a person edited does.
  async isTwin(mod) {
    if (mod === MOD) return false;
    try {
      return JSON.parse(await readTextFile(`${this.mods}/${mod}/mod.json`)).page?.name === "Metrics";
    } catch {
      // A mod with a broken manifest has no page.
      return false;
    }
  }

  async folders() {
    const mods = await filesIn(this.mods, () => true);
    const isListed = await Promise.all(mods.map(async mod => await exists(`${this.mods}/${mod}/dashboards`) && !await this.isTwin(mod)));
    return mods.filter((_, i) => isListed[i]);
  }

  // Runs `act` after the reads and writes before it. A read that began before a write could otherwise end last, and bring
  // the old list back.
  inTurn(act) {
    const done = this.last.then(act);
    // The caller gets the error of `act`, and the next turn starts anyway.
    this.last = done.then(() => {}, () => {});
    return done;
  }

  // Reads every file again, and returns whether something in them changed.
  read() {
    return this.inTurn(() => this.readFiles());
  }

  async readFiles() {
    const found = [];
    for (const folder of await this.folders()) {
      // A clone of this page keeps the copies that the person made before.
      const mod = folder === MOD ? "metrics" : folder;
      const [shipped, copied] = [`${this.mods}/${folder}/dashboards`, `${this.root}/${mod}`];
      const [originals, copies] = [await jsonIn(shipped), await jsonIn(copied)];
      for (const file of new Set([...originals, ...copies])) {
        const isCopy = copies.includes(file);
        found.push(await this.open(`${mod}/${file}`, {
          path: `${isCopy ? copied : shipped}/${file}`, target: `${copied}/${file}`, isShipped: !isCopy, hasOriginal: originals.includes(file),
        }));
      }
    }
    for (const file of await jsonIn(this.root)) {
      const path = `${this.root}/${file}`;
      found.push(await this.open(file, { path, target: path, isShipped: false, hasOriginal: false }));
    }
    const read = found.filter(Boolean).sort((a, b) => a.order - b.order || a.name.localeCompare(b.name) || (a.key < b.key ? -1 : 1));
    const seen = list => JSON.stringify(list.map(({ key, path, text, error }) => [key, path, text, error]));
    const isChanged = seen(read) !== seen(this.list);
    if (isChanged) this.list = read;
    return isChanged;
  }

  async open(key, at) {
    const name = key.split("/").pop().replace(/\.json$/, "");
    const before = this.list.find(dashboard => dashboard.key === key);
    let text = null;
    try {
      text = await readTextFile(at.path);
      if (text === null) return null;
      const { charts, ...content } = parse(text);
      return { key, ...at, text, error: null, name: content.name, order: content.order ?? LAST, content, charts: withIds(charts, before?.charts) };
    } catch (error) {
      return { key, ...at, text, error: error.message, name, order: before?.order ?? LAST, content: null, charts: [] };
    }
  }

  // Writes `charts` into `dashboard`, and returns the change. A mod's dashboard goes into the person's copy.
  async save(dashboard, charts) {
    if (dashboard.error) throw new Error(`${dashboard.path} can't be read, so it was not changed.`);
    const change = { path: dashboard.target, before: dashboard.isShipped ? null : dashboard.text, after: textFor(dashboard.content, charts) };
    await this.inTurn(async () => {
      await this.write(change);
      // The next read finds the ids by the content of the charts, in the list that the last read made.
      const listed = this.list.find(({ key }) => key === dashboard.key) ?? dashboard;
      listed.charts = charts;
    });
    return change;
  }

  async add(name) {
    const file = fileName(name, await jsonIn(this.root));
    const order = Math.max(0, ...this.list.map(dashboard => dashboard.order)) + 10;
    const change = { path: `${this.root}/${file}`, before: null, after: textFor({ name, order }, []) };
    await this.apply(change);
    return { change, key: file };
  }

  async remove(dashboard) {
    const change = { path: dashboard.target, before: dashboard.text, after: null };
    await this.apply(change);
    return change;
  }

  async undo({ path, before, after }) {
    await this.apply({ path, before: after, after: before });
  }

  apply(change) {
    return this.inTurn(() => this.write(change));
  }

  // Writes one file, or deletes it for a null `after`, unless it holds something else than `before` by now.
  async write({ path, before, after }) {
    if (after !== null) return writeTextFile(path, after, before);
    if (await readTextFile(path) !== before) throw new Error(`${path} has changed since. It was not deleted.`);
    return unlink(path);
  }

  // Calls `changed` after each change of a file. Folders that appear later are watched from the next call on.
  async watch(cx, changed) {
    await mkdir(this.root, { recursive: true });
    for (const folder of [this.root, ...(await this.folders()).map(mod => `${this.mods}/${mod}/dashboards`)]) {
      if (this.watched.has(folder)) continue;
      this.watched.set(folder, watchFolder(folder));
      cx.spawn(cx => this.follow(folder, cx, changed));
    }
  }

  async follow(folder, cx, changed) {
    try {
      while (this.watched.has(folder)) {
        await this.watched.get(folder);
        if (!this.watched.has(folder)) return;
        // A change during the read below ends this watch at once.
        this.watched.set(folder, watchFolder(folder));
        await changed(cx);
      }
    } catch {
      // The folder is gone, or it cannot be watched. The page reads it again when it comes on screen.
      this.watched.delete(folder);
    }
  }

  close() {
    for (const watch of this.watched.values()) watch.cancel();
    this.watched.clear();
  }
}
