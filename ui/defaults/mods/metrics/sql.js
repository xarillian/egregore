// The published tables as the menus offer them, and the queries that the page writes itself.
import { SAME, quoted } from "./labels.js";

export const TYPES = { bars: "Bars", columns: "Columns", line: "Line", grid: "Grid", number: "Number", table: "Table" };

export const NAMES = {
  day: "Day", skill: "Skill", agent: "Agent", harness: "Harness", project: "Project", issue: "Issue", model: "Model",
  tool: "Tool", review: "Review", result: "Result", kind: "Kind", answered_by: "Answered by", answer: "Answer",
};

const READ = "input + cache_read + cache_write";
const measure = (name, sql, more = {}) => ({ name, sql, addsUp: true, ...more });

// What the menus offer. The parts of a measure that `addsUp` make its whole.
export const TABLES = {
  skill_uses: { name: "Skill uses", by: ["skill", "agent", "day", "harness", "project", "issue"], measures: { uses: measure("Uses", "sum(uses)") } },
  tokens: {
    name: "Tokens",
    by: ["day", "model", "agent", "harness", "project", "issue"],
    measures: {
      output: measure("Tokens written", "sum(output)"),
      input: measure("Tokens read", `sum(${READ})`),
      cached: measure("Share read from cache", `100.0 * sum(cache_read) / sum(${READ})`, { addsUp: false, isPercent: true }),
      requests: measure("Requests", "sum(requests)"),
    },
  },
  sessions: { name: "Sessions", by: ["day", "agent", "harness", "project", "issue"], measures: { sessions: measure("Sessions", "sum(sessions)") } },
  tool_calls: { name: "Tool calls", by: ["tool", "agent", "day", "harness", "project"], measures: { calls: measure("Tool calls", "sum(calls)") } },
  reviews: { name: "Reviews", by: ["review", "result", "day", "project"], measures: { reviews: measure("Reviews", "sum(reviews)") } },
  answers: {
    name: "Answers",
    by: ["answered_by", "answer", "day"],
    measures: {
      answers: measure("Answers", "sum(answers)"),
      minutes: measure("Minutes to answer", "1.0 * sum(minutes) / sum(answers)", { addsUp: false }),
    },
  },
  snags: { name: "Snags", by: ["kind", "day", "project"], measures: { snags: measure("Snags", "sum(snags)") } },
};

// Every published table with its columns, for a person who writes SQL.
export const PUBLISHED = {
  skill_uses: ["day", "skill", "agent", "harness", "project", "issue", "uses"],
  tokens: ["day", "model", "agent", "harness", "project", "issue", "requests", "input", "cache_read", "cache_write", "output"],
  sessions: ["day", "agent", "harness", "project", "issue", "sessions"],
  tool_calls: ["day", "tool", "agent", "harness", "project", "issue", "calls", "succeeded", "failed"],
  reviews: ["day", "review", "result", "project", "issue", "pull_request", "reviews"],
  answers: ["day", "answered_by", "answer", "project", "issue", "answers", "minutes"],
  snags: ["day", "kind", "model", "project", "snags"],
  issues: ["issue", "project", "title", "state", "opened", "closed"],
  pull_requests: ["pull_request", "issue", "project", "title", "state", "opened", "merged"],
  runs: ["issue", "pull_request", "project", "step", "harness", "model", "started", "ended", "outcome"],
  step_changes: ["issue", "project", "step", "waits_on", "since", "until"],
  skills: ["skill"],
  usage_limits: ["time", "harness", "resets"],
};

export const FIRST_QUERY = { table: "tokens", measure: "output", by: "day" };

// Whether the person wrote the query of `chart` as SQL.
export const isOwn = chart => typeof chart.query === "string";
export const measureOf = ({ table, measure }) => TABLES[table].measures[measure];
export const canSplit = (table, by) => TABLES[table].by.filter(column => column !== by && column !== "day" && column !== "issue");

// Returns `query` with only the choices that its table and the chart type can draw.
export function settle(query, type) {
  const table = TABLES[query.table];
  const measure = table.measures[query.measure] ? query.measure : Object.keys(table.measures)[0];
  if (type === "number") return { table: query.table, measure };
  const by = table.by.includes(query.by) ? query.by : table.by[0];
  const kept = table.by.includes(query.split) && query.split !== by ? query.split : undefined;
  const split = kept ?? (type === "grid" ? canSplit(query.table, by)[0] : undefined);
  return { table: query.table, measure, by, ...(split ? { split } : {}) };
}

// The columns that hold null for what belongs to no issue, skill, or tool.
const isNamed = columns => columns.filter(column => ["issue", "skill", "tool"].includes(column)).map(column => `${column} is not null`);
const IN_PROJECT = "project = coalesce(:project, project)";

// How a query reads `column`. The page adds up the values that count together, which it cannot do with a ratio.
function readAs(column, { addsUp }) {
  if (addsUp || !Object.hasOwn(SAME, column)) return column;
  const cases = Object.entries(SAME[column]).map(([value, as]) => `when ${quoted(value)} then ${quoted(as)}`);
  return `case ${column} ${cases.join(" ")} else ${column} end`;
}

function select({ table, columns, value, where, order }, names = columns) {
  return [
    `select ${[...columns.map((column, i) => column === names[i] ? column : `${column} as ${names[i]}`), value].join(", ")}`, `from ${table}`, ...(where.length ? [`where ${where.join("\n  and ")}`] : []),
    ...(columns.length ? [`group by ${columns.join(", ")}`, `order by ${order}`] : []),
  ].join("\n");
}

// The join keeps the skills that no agent used.
const EACH_SKILL = `select skills.skill, coalesce(sum(uses), 0) as uses
from skills
left join skill_uses u on u.skill = skills.skill
  and day >= :since
  and ${IN_PROJECT}
group by skills.skill
order by uses desc`;

function sqlOver(query, columns, where = []) {
  const { table, measure, by } = query;
  const read = columns.map(column => readAs(column, measureOf(query)));
  return select({
    table, columns: read, value: `${measureOf(query).sql} as ${measure}`, where: ["day >= :since", IN_PROJECT, ...isNamed([by, query.split]), ...where],
    // The newest day first, because an answer that is too long loses its last rows.
    order: by === "day" ? "day desc" : `${measure} desc`,
  }, columns);
}

// The SQL of a query made with the menus.
export function sqlOf(query) {
  if (query.by === "skill" && !query.split) return EACH_SKILL;
  return sqlOver(query, [query.by, query.split].filter(Boolean));
}

export const textOf = chart => isOwn(chart) ? chart.query : sqlOf(chart.query);

// The values of the split over all time and all projects, the largest first, so that no filter changes the color of a
// series.
export function seriesSql(query) {
  const { table, measure, by, split } = query;
  const { addsUp, sql } = measureOf(query);
  return select({ table, columns: [split], value: `${addsUp ? sql : "count(*)"} as ${measure}`, where: isNamed([by, split]), order: "2 desc, 1" });
}

// The measure for each name with no split, because the parts of a ratio do not add up to it.
export const wholeSql = query => sqlOver(query, [query.by]);

// The measure for each name over the values of the split that are not in `names`.
export function restSql(query, names) {
  const known = names.filter(name => name !== null).map(quoted).join(", ");
  const isRest = `${readAs(query.split, measureOf(query))} not in (${known})`;
  // `not in` is null for a null value, which `where` leaves out.
  return sqlOver(query, [query.by], [names.includes(null) ? isRest : `(${isRest} or ${query.split} is null)`]);
}

// `column` is "issue" or "pull_request".
export const titlesSql = (column, names) => `select ${column}, title from ${column}s where ${column} in (${names.map(quoted).join(", ")})`;

export const FIRST_TOKENS = "select min(day) as day from tokens";

// Without the tool calls, whose sessions are in `sessions` too, because the daemon reads the whole log for them.
export const PROJECTS = Object.keys(PUBLISHED).filter(table => table !== "tool_calls" && PUBLISHED[table].includes("project"))
  .map(table => `select project from ${table}`).join("\nunion ");

export const readsTokens = chart => isOwn(chart) ? /\btokens\b/i.test(chart.query) : chart.query.table === "tokens";
