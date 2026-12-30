// The graph of what blocks the queue, and where each issue stands in it. Every function here is pure.
import { inQueue, inScope } from "./queue.js";

// The form in which a graph names an issue of another project.
const fullKey = (project, issue) => (issue.startsWith("#") ? `${project}${issue}` : `${project}/${issue}`);

// Returns a function that gives an issue the same id in every graph: by its web page, or else by its project and key.
function identify(issues, graphs) {
  const ids = new Map();
  const learn = (url, id) => { if (url && !ids.has(url)) ids.set(url, id); };
  for (const { url, project, issue } of issues) learn(url, fullKey(project, issue));
  for (const { project, issues } of graphs) for (const { url, key, outside } of issues) if (!outside) learn(url, fullKey(project, key));
  for (const { issues } of graphs) for (const { url, key } of issues) learn(url, key);
  return (project, { url, key, outside }) => ids.get(url) ?? (outside ? key : fullKey(project, key));
}

function stateOf(queued, boxes) {
  if (queued && inQueue(queued)) return "queued";
  return queued || boxes.some(({ progress }) => progress === "finished") ? "finished" : "other";
}

function boxOf(id, seen, queued) {
  const own = seen.find(({ outside }) => !outside) ?? seen[0];
  return {
    id,
    // Null for an issue that only the graph of another project has.
    project: queued?.project ?? (own.outside ? null : own.project),
    key: queued?.issue ?? own.key,
    title: queued?.title ?? own.title,
    url: queued?.url ?? own.url,
    state: stateOf(queued, seen),
    issue: queued ?? null,
  };
}

function uniqueEdges(edges) {
  return [...new Map(edges.map((edge) => [`${edge.from}\n${edge.to}`, edge])).values()];
}

// Returns, for each issue, every issue that it leads to. An issue in a cycle leads to itself.
function reachesOf(ids, edges) {
  const next = new Map(ids.map((id) => [id, []]));
  for (const { from, to } of edges) next.get(from).push(to);
  return new Map(ids.map((id) => {
    const reached = new Set();
    const left = [...next.get(id)];
    while (left.length) {
      const at = left.pop();
      if (reached.has(at)) continue;
      reached.add(at);
      left.push(...next.get(at));
    }
    return [id, reached];
  }));
}

// The edges to draw: those that no longer path implies, and every edge at a cycle.
function drawnEdges(edges, reaches) {
  const inCycle = (id) => reaches.get(id).has(id);
  const isImplied = ({ from, to }) =>
    edges.some((edge) => edge.from === from && edge.to !== to && reaches.get(edge.to).has(to));
  return edges.filter((edge) => inCycle(edge.from) || inCycle(edge.to) || !isImplied(edge));
}

// Returns the column of each issue: just left of what it blocks, else as far right as its longest chain of blockers.
function columnsOf(ids, edges, reaches) {
  // Without the edges inside a cycle no path returns, so each walk below ends.
  const forward = edges.filter(({ from, to }) => !reaches.get(to).has(from));
  const once = (compute) => {
    const known = new Map();
    const get = (id) => {
      if (!known.has(id)) known.set(id, compute(id, get));
      return known.get(id);
    };
    return get;
  };
  const depth = once((id, depth) => Math.max(-1, ...forward.filter(({ to }) => to === id).map(({ from }) => depth(from))) + 1);
  const column = once((id, column) => {
    const blocked = forward.filter(({ from }) => from === id).map(({ to }) => column(to));
    return blocked.length ? Math.min(...blocked) - 1 : depth(id);
  });
  return new Map(ids.map((id) => [id, column(id)]));
}

// Returns a place for each issue that `edges` names, each in the next free row of its column, and the edges to draw.
export function placed(edges) {
  const ids = [...new Set(edges.flatMap(({ from, to }) => [from, to]))];
  const reaches = reachesOf(ids, edges);
  const columns = columnsOf(ids, edges, reaches);
  const rows = new Map();
  const places = new Map(ids.map((id) => {
    const column = columns.get(id);
    const row = rows.get(column) ?? 0;
    rows.set(column, row + 1);
    return [id, { column, row }];
  }));
  return { places, edges: drawnEdges(edges, reaches) };
}

// Returns the boxes and edges of what blocks the issues of `work()` in `scope`, and `loose`, the issues without either.
export function queueGraph(issues, graphs, scope) {
  const idOf = identify(issues, graphs);
  const queued = new Map(issues.map((issue) => [idOf(issue.project, { url: issue.url, key: issue.issue, outside: false }), issue]));
  const wanted = new Set([...queued].filter(([, issue]) => inQueue(issue) && inScope(scope)(issue)).map(([id]) => id));
  const seen = new Map();
  const all = uniqueEdges(graphs.flatMap(({ project, issues, edges }) => {
    const ids = new Map(issues.map((issue) => [issue.key, idOf(project, issue)]));
    for (const issue of issues) {
      const id = ids.get(issue.key);
      seen.set(id, [...(seen.get(id) ?? []), { ...issue, project }]);
    }
    return edges.map(({ from, to }) => ({ from: ids.get(from), to: ids.get(to) })).filter(({ from, to }) => from && to);
  }));
  const blockers = new Set(all.filter(({ to }) => wanted.has(to)).map(({ from }) => from));
  const { places, edges } = placed(all.filter(({ to }) => wanted.has(to) || blockers.has(to)));
  return {
    boxes: [...places].map(([id, place]) => ({ ...boxOf(id, seen.get(id), queued.get(id)), ...place })),
    edges,
    loose: [...queued].filter(([id]) => wanted.has(id) && !places.has(id)).map(([, issue]) => issue),
  };
}

// Returns everything that `id` waits on and that waits on it, with the edges between them.
export function pathOf(edges, id) {
  const boxes = new Set([id]);
  const lit = new Set();
  const walk = (from, to) => {
    const left = [id];
    const visited = new Set();
    while (left.length) {
      const at = left.pop();
      if (visited.has(at)) continue;
      visited.add(at);
      for (const edge of edges.filter((edge) => edge[from] === at)) {
        lit.add(edge);
        boxes.add(edge[to]);
        left.push(edge[to]);
      }
    }
  };
  walk("from", "to");
  walk("to", "from");
  return { boxes, edges: lit };
}

const LINE = 31;

// Returns a title in at most two lines that fit a box.
export function titleLines(title) {
  const cut = (text, most) => (text.length > most ? `${text.slice(0, most - 1)}…` : text);
  if (title.length <= LINE) return [title];
  const space = title.lastIndexOf(" ", LINE);
  const at = space > 0 ? space : LINE;
  return [title.slice(0, at), cut(title.slice(at).trimStart(), LINE)];
}
