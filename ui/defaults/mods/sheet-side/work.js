// The work the sidebar lists under Agents: the aeon, then each agent egregore
// launched, named by its stage and its issue, then every other running agent.
// frame/palette repeats these functions: a screen cannot import a mod's file.

const STAGE_NAMES = { implement: "impl" };
export const AEON = "aeon";

// Keep the same title rules as the shipped Agents list.
const clean = s => (s ?? "").replace(/^(?:\[ [!.] \] |[✋⏳]\uFE0F?(?=\s)|(?!(?:\p{Emoji}\uFE0F|[#*]\u20E3))[^\p{L}\p{N}\p{Ps}\p{Pi}\p{Emoji_Presentation}])+/u, "").trim();

export function labelsFor(list, panes, spaces) {
  const leads = new Map();
  for (const pane of panes) {
    if (!pane.terminal) continue;
    const lead = leads.get(pane.tab);
    if (!lead || (!lead.program?.agent && (pane.program?.agent || (!lead.focused && pane.focused)))) leads.set(pane.tab, pane);
  }
  const tabs = new Map(spaces.flatMap(s => s.tabs).map(tab => [tab.id, tab]));
  const counts = new Map();
  for (const a of list) counts.set(a.tab, (counts.get(a.tab) ?? 0) + 1);
  const labels = new Map();
  const seen = new Map();
  for (const a of list) {
    const tab = tabs.get(a.tab);
    const many = counts.get(a.tab) > 1;
    const lead = many ? a : leads.get(a.tab);
    const program = lead?.program?.name;
    const live = clean(lead?.title);
    const path = /^[~/]|^[A-Za-z]:\\/.test((lead?.title ?? "").replace(/^[^\p{L}\p{N}~/]+/u, ""));
    const telling = live && live !== (lead?.terminal ?? lead?.address) && live !== program && !path && !live.includes("@") && live.toLowerCase() !== lead?.program?.key;
    const label = tab ? ((tab.name === program || !tab.named || many) && telling ? live : tab.name) : a.title || a.program?.name || "";
    const detail = /^\d+$/.test(label) ? null : label;
    const key = JSON.stringify([a.space_name, detail]);
    seen.set(key, (seen.get(key) ?? 0) + 1);
    labels.set(a.address, { label, detail, key });
  }
  for (const entry of labels.values()) {
    if (entry.detail === null && seen.get(entry.key) > 1) entry.detail = entry.label;
  }
  return labels;
}

// The archons at work: { name, title }, where `title` is the full name. One that you woke counts from the wake on.
export function workingArchons({ running, archons, changes }) {
  if (!running) return [];
  const woken = new Set(changes.filter(change => change.kind === "wake").map(change => change.archon));
  return archons.filter(({ name, state }) => ["starting", "working"].includes(state) || woken.has(name))
    .map(({ name }) => ({ name: shortArchonName(name), title: name }));
}

// An archon of a project is called `<owner>__<repo>__<name>`.
const shortArchonName = name => name.split("__").slice(2).join("__") || name;

// The name egregore's labels give a terminal, or null without one.
function workName(labels) {
  if (labels?.["egregore.role"] === AEON) return AEON;
  const stage = labels?.["egregore.stage"];
  if (!stage) return null;
  const number = (labels["egregore.issue"] ?? labels["egregore.pull_request"] ?? "").replace(/^#/, "");
  return [STAGE_NAMES[stage] ?? stage, number].filter(Boolean).join("-");
}

// A helper's work shows under the agent that started it, which already has a row,
// until the helper needs the person.
function helps(address, byAddress, listed) {
  const seen = new Set([address]);
  for (let parent = byAddress.get(address)?.parent; parent && !seen.has(parent); parent = byAddress.get(parent)?.parent) {
    if (listed.has(parent)) return true;
    seen.add(parent);
  }
  return false;
}

// One row per running agent: { address, name, title, mark: "aeon" | "agent" | "blocked" }.
export function workRows(terminals, agents, panes, spaces) {
  const titles = labelsFor(agents, panes, spaces);
  // An agent egregore did not label goes by its tab's title, not its number.
  const nameOf = agent => {
    const label = titles.get(agent.address)?.label ?? "";
    return label && !/^\d+$/.test(label) ? label : agent.program?.name || label;
  };
  const byAddress = new Map(terminals.map(terminal => [terminal.address, terminal]));
  const statuses = new Map(agents.map(agent => [agent.address, agent.status]));
  const daemon = address => byAddress.get(address)?.labels?.["egregore.role"] === "daemon";
  const waits = address => ["blocked", "error"].includes(statuses.get(address) ?? byAddress.get(address)?.status);
  const mark = (address, name) => waits(address) ? "blocked" : name === AEON ? AEON : "agent";
  const labelled = terminals
    .filter(terminal => terminal.state === "live" && !daemon(terminal.address))
    .map(terminal => ({ address: terminal.address, name: workName(terminal.labels), title: terminal.labels?.["egregore.title"] }))
    .filter(row => row.name);
  const known = new Set(labelled.map(row => row.address));
  const others = agents
    .filter(agent => !known.has(agent.address) && !daemon(agent.address))
    .map(agent => ({ address: agent.address, name: nameOf(agent), title: agent.title }));
  const rows = [...labelled.filter(row => row.name === AEON), ...labelled.filter(row => row.name !== AEON), ...others];
  const listed = new Set(rows.map(row => row.address));
  return rows.filter(row => waits(row.address) || !helps(row.address, byAddress, listed)).map(row => ({ ...row, mark: mark(row.address, row.name) }));
}
