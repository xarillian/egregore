// Turns the answer to a query into what a chart type draws.
import { isWork, merged, word } from "./labels.js";
import { NAMES, isOwn, measureOf } from "./sql.js";

export const SHAPE = {
  bars: "Select a name, then a number. A text column between them splits each bar.",
  columns: "Select a name, then a number. A text column between them splits each column.",
  line: "Select a name, then a number. A text column between them draws one line for each value.",
  grid: "Select a row, a column, then a number.",
  number: "Select one number.",
  table: "The table shows every column you select.",
};
export const NOTHING = "nothing";
const MOST_SERIES = 4;
// More days than this in a row are left as the answer has them, because a wrong day would add thousands.
const MOST_DAYS = 1100;
const DAY = 86_400_000;
const isDay = text => /^\d{4}-\d\d-\d\d$/.test(text) && !Number.isNaN(Date.parse(text));
const isNumber = value => typeof value === "number" && Number.isFinite(value);

// The day `n` days before `day`.
export const daysBefore = (day, n) => new Date(Date.parse(day) - n * DAY).toISOString().slice(0, 10);

// The calendar day at `time` where this computer is.
export function dayOf(time) {
  const date = new Date(time);
  return [date.getFullYear(), date.getMonth() + 1, date.getDate()].map(part => String(part).padStart(2, "0")).join("-");
}

// The first day of a range of `range` days that ends today, or null for all time.
export const sinceOf = (range, today) => range ? daysBefore(today, range - 1) : null;

function missingDays(keys, end) {
  const first = keys.filter(isDay).sort()[0];
  const count = first ? Math.round((Date.parse(end) - Date.parse(first)) / DAY) : 0;
  if (count > MOST_DAYS) return [];
  const known = new Set(keys);
  return Array.from({ length: Math.max(0, count + 1) }, (_, n) => daysBefore(end, n)).filter(day => !known.has(day));
}

// The series to draw, in the order of `order`: the values of the split, then the rest as "Other". `values` are those in
// the answer. `hue` is the index of a color, or "x" for the gray one.
export function series(values, { order, type, column }) {
  const isRest = value => column === "project" && value === "other";
  const all = [...order, ...values.filter(value => !order.includes(value))];
  const named = value => ({ value, label: word(column, value) });
  if (type === "grid") return { shown: all.map((value, i) => ({ ...named(value), hue: i })), rest: [] };
  const candidates = all.filter(value => !isRest(value));
  const hasRest = all.length > MOST_SERIES || candidates.length < all.length;
  const top = candidates.slice(0, MOST_SERIES);
  const shown = top.map((value, i) => ({ ...named(value), hue: i }));
  return { shown: hasRest ? [...shown, { label: "Other", hue: "x", isRest: true }] : shown, rest: all.filter(value => !top.includes(value)) };
}

// The top of an axis for values up to `max`, and its ticks from 0.
export function scale(max) {
  const top = max > 0 ? max : 1;
  const raw = top / 3;
  const power = 10 ** Math.floor(Math.log10(raw));
  const step = Math.max((([1, 2, 5, 10].find(step => step * power >= raw)) ?? 10) * power, max > 3 ? 1 : 0.1);
  const count = Math.ceil(top / step - 1e-9);
  return { top: count * step, ticks: Array.from({ length: count + 1 }, (_, i) => i * step) };
}

const only = reason => ({ reason });
const sumBy = (map, key, value) => map.set(key, (map.get(key) ?? 0) + value);

// Reads the columns of an answer: the names in the first, the number in the first numeric one after it, and a split
// between them.
function columnsOf({ columns, rows }, type) {
  const isNumeric = i => rows.some(row => isNumber(row[i])) && rows.every(row => row[i] === null || isNumber(row[i]));
  const at = columns.findIndex((_, i) => i > 0 && isNumeric(i));
  if (at < 0 || (type === "grid" && at < 2)) return null;
  return { at, hasSplit: at > 1 };
}

const largestFirst = sums => [...sums.keys()].sort((a, b) => sums.get(b) - sums.get(a));

// The values of the split in the answer to `seriesSql`, the largest first.
export function orderOf({ rows }, column) {
  const sums = new Map();
  for (const [value, sum] of rows) sumBy(sums, merged(column, value), sum ?? 0);
  return largestFirst(sums);
}

function wholeOf(answer) {
  return answer ? new Map(answer.rows.map(([name, value]) => [name, value ?? 0])) : null;
}

// Returns what `chart` draws of `answer`: `{ total }` for a number, `{ columns, rows }` for a table of a person's own
// query, `{ list, names, ... }` for the rest, or `{ reason }` when there is nothing to draw. `more` holds the answers to
// the page's own queries, each of which can be missing: `series`, `whole`, and `rest`.
export function shape(answer, chart, { today, more = {} }) {
  const { columns, rows, cut_short: isCut } = answer;
  const { type } = chart;
  const cutAt = isCut ? rows.length : null;
  if (!rows.length) return only(NOTHING);
  if (type === "number") {
    const total = rows[0].findLast(isNumber);
    if (total !== undefined) return { total, isPercent: !isOwn(chart) && Boolean(measureOf(chart.query).isPercent) };
    return only(rows[0].every(value => value === null) ? NOTHING : SHAPE.number);
  }
  const isRaw = isOwn(chart) && type === "table";
  if (isRaw) return { columns, rows, cutAt };
  const found = columnsOf(answer, type);
  // A ratio over nothing is null.
  if (!found) return only(columns.length > 1 && rows.every(row => row.at(-1) === null) ? NOTHING : SHAPE[type]);
  const drawn = listed(answer, chart, found, { end: cutAt && isOwn(chart) ? null : today, more });
  // The query by skill has a row for each unused skill, and a grid leaves out what is 0.
  const needsUse = type === "grid" || (!isOwn(chart) && drawn.by === "skill");
  if (needsUse && drawn.list.every(({ value }) => !value)) return only(NOTHING);
  return { ...drawn, cutAt };
}

// `end` is the last day to fill, or null when the answer may lack days that have rows.
function listed({ columns, rows }, chart, { at, hasSplit }, { end, more }) {
  const { type } = chart;
  const [by, split] = columns;
  const measure = isOwn(chart) ? null : measureOf(chart.query);
  // The values of a person's own query can be ratios, which do not add up.
  const nameIn = measure ? merged : (_column, value) => value;
  const parts = new Map();
  const sums = new Map();
  for (const row of rows) {
    const value = row[at] ?? 0;
    const key = nameIn(by, row[0]);
    const name = hasSplit ? nameIn(split, row[1]) : null;
    if (!parts.has(key)) parts.set(key, new Map());
    sumBy(parts.get(key), name, value);
    sumBy(sums, name, value);
  }
  if (end && by === "day" && (type === "columns" || type === "line")) for (const day of missingDays([...parts.keys()], end)) parts.set(day, new Map());
  const addsUp = measure?.addsUp ?? true;
  const values = largestFirst(sums);
  const order = more.series ? orderOf(more.series, split) : values;
  const drawn = hasSplit ? series(values, { order, type, column: split }) : { shown: [], rest: [] };
  const whole = wholeOf(more.whole);
  const rest = wholeOf(more.rest);
  // A ratio over the rest cannot be added up from its parts.
  const names = addsUp || rest ? drawn.shown : drawn.shown.filter(({ isRest }) => !isRest);
  const list = [...parts].map(([key, of]) => {
    const sumOf = keys => keys.reduce((sum, value) => sum + (of.get(value) ?? 0), 0);
    const partOf = ({ value, isRest }) => isRest ? addsUp ? sumOf(drawn.rest) : rest.get(key) ?? 0 : of.get(value) ?? 0;
    return { key, parts: names.map(partOf), value: hasSplit && !addsUp && whole ? whole.get(key) ?? 0 : sumOf([...of.keys()]) };
  });
  if (by === "day") list.sort((a, b) => String(a.key) < String(b.key) ? -1 : 1);
  else if (measure) list.sort((a, b) => b.value - a.value || (String(a.key) < String(b.key) ? -1 : 1));
  return {
    by, list, names, isStacked: hasSplit && addsUp, isPercent: measure?.isPercent ?? false,
    valueName: measure?.name ?? NAMES[columns[at]] ?? columns[at],
  };
}

// The names in the columns `issue` and `pull_request` of what is drawn, for each column.
export function workIn(shaped) {
  if (shaped.list) return isWork(shaped.by) ? [[shaped.by, shaped.list.map(({ key }) => key).filter(key => key !== null)]] : [];
  return (shaped.columns ?? []).flatMap((column, i) => isWork(column) ? [[column, [...new Set(shaped.rows.map(row => row[i]).filter(value => value !== null))]]] : []);
}
