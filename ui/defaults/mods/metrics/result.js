// What a chart shows for the time and the project of the page, and the queries that it needs for that.
import { WorkNames } from "./labels.js";
import { NOTHING, orderOf, series, shape, workIn } from "./shape.js";
import { isOwn, measureOf, restSql, seriesSql, textOf, titlesSql, wholeSql } from "./sql.js";

// The titles of more names than this would make a query of many kilobytes.
const MOST_TITLES = 500;

function nothing({ project, since }, projectName) {
  if (since) return "Nothing recorded for this project and time.";
  return project ? `Nothing recorded for ${projectName}.` : "Nothing recorded.";
}

// The page's own queries that a chart made with the menus needs beside its own.
function extras(chart, filters, get) {
  const { query, type } = chart;
  if (isOwn(chart) || !query.split || type === "number") return {};
  const read = { series: get({ sql: seriesSql(query) }) };
  if (measureOf(query).addsUp) return read;
  read.whole = get({ sql: wholeSql(query), ...filters });
  const order = read.series && !read.series.error ? orderOf(read.series, query.split) : null;
  if (type === "grid" || !order) return read;
  const { shown } = series([], { order, type, column: query.split });
  if (shown.some(({ isRest }) => isRest)) read.rest = get({ sql: restSql(query, shown.filter(({ isRest }) => !isRest).map(({ value }) => value)), ...filters });
  return read;
}

// The names of issues and pull requests in `shaped`, by column, with the titles that are known.
function namesIn(shaped, get) {
  return new Map(workIn(shaped).map(([column, names]) => {
    const titles = names.length ? get({ sql: titlesSql(column, names.slice(0, MOST_TITLES)) }) : null;
    return [column, new WorkNames(names, new Map(titles?.rows ?? []))];
  }));
}

// Returns `{ needs, isReady, error, reason, shaped, names, uses }`. It is ready when each query in `needs` has an answer.
// `error` says why the chart cannot be drawn, and `reason` what is missing. `lookUp` returns the answer to a query, or
// null before it has one.
export function result(chart, { since, project, today, projectName }, lookUp) {
  const filters = { since: since ?? undefined, project: project ?? undefined };
  const needs = [];
  const uses = [];
  const get = query => {
    const answer = lookUp(query);
    needs.push(query);
    uses.push(answer);
    return answer;
  };
  const answer = get({ sql: textOf(chart), ...filters });
  const more = extras(chart, filters, get);
  const done = found => ({ needs, uses, isReady: uses.every(answer => answer !== null), error: null, reason: null, shaped: null, names: new Map(), ...found });
  if (!answer) return done({});
  if (answer.error) return done({ error: answer.error });
  const known = Object.fromEntries(Object.entries(more).filter(([, answer]) => answer && !answer.error));
  const shaped = shape(answer, chart, { today, more: known });
  if (shaped.reason === NOTHING) return done({ reason: nothing({ project, since }, projectName) });
  if (shaped.reason) return done({ error: shaped.reason });
  return done({ shaped, names: namesIn(shaped, get) });
}

// Whether two results come from the same answers.
export const isSame = (a, b) => a.uses.length === b.uses.length && a.uses.every((answer, i) => answer === b.uses[i]);

