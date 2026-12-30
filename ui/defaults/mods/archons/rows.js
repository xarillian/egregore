// The pages of an archon, and what each row on them changes. Draws nothing, so tests can run it alone.
//
// A row is as `settings.js` describes it. With `archon` its key is one of that archon's own settings, and with `slot` its
// `field` is one of an entry of `role_slots`. The rows that the prototype does not have come after its own.
import { CONTEXT_LIMIT, EFFORT, HARNESSES, ROLE, ROLE_MORE, contextLimit, s } from "./settings.js";

export const PARTS = [["instructions", "Instructions"], ["harness", "Harness"], ["triggers", "Triggers"], ["limits", "Limits"], ["access", "Access"]];
export const partsOf = archon => archon.isAeon ? PARTS.slice(0, 3) : PARTS;

const EVENTS = [["pr_opened", "Pull request opens"], ["pr_merged", "Pull request merges"], ["pr_closed", "Pull request closes"], ["run_ended", "Agent finishes"]];
const GRANTS = [["observe", "See agents"], ["logs", "Read the daemon log"], ["mailbox_ingress", "Message archons"], ["swarm_control", "Message agents and wake archons"], ["daemon_control", "Pause and stop the daemon"]];
const WATCH = ["watch", "factory"];
const NOTIFY = ["notify", "herdr"];
// egregore skips an entry without slots, and it never runs an archon twice, so one slot at each time says it all.
const SLOTS = { daytime_slots: 1, nighttime_slots: 1 };

const of = archon => (name, key, type, def, more) => ({ ...s(name, key, type, def, more), archon });
const projects = v => v.places().filter(({ project }) => project !== null).map(({ project }) => [project, v.shortName(project)]);
const valueOf = (v, archon, key) => v.readArchon(archon, key.split(".")).value;
// An empty list is the default, so it takes the key out of the file.
const orUnset = put => items => put(items?.length ? items : null);

const INSTRUCTIONS = (v, { full_name: role }) => [
  ...ROLE(v, null, role),
  s("Commands", ["agents", role, "commands"], "skills", [], { role, kind: "commands", help: `${role === "aeon" ? "The aeon" : "The archon"} can use these commands of yours.` }),
  ...ROLE_MORE(role),
];

// Harness ---------------------------------------------------------------------

const entryRow = (slot, name, field, type, def, more) => ({ ...s(name, ["role_slots", slot.index, field], type, def, more), slot, field });
const modelRow = (v, harness) => ({ from: harness, falls: v.value(null, ["harnesses", harness, "default_model"]) });
const fallbackFields = v => slot => [
  entryRow(slot, "Harness", "harness", "menu", null, { of: HARNESSES }),
  entryRow(slot, "Model", "model", "model", "", modelRow(v, slot.fields.harness)),
];

// Where the harness of an archon is written: its first entry of `role_slots`, or its own settings while it has none. The
// aeon has only entries.
function runsOn(v, archon) {
  const [first] = v.slotsOf(archon.full_name);
  if (first) return { first, harness: first.fields.harness, at: (...row) => entryRow(first, ...row) };
  if (archon.isAeon) {
    const slot = v.newSlot({ role: "aeon", ...SLOTS });
    return { first: null, harness: null, at: (...row) => entryRow(slot, ...row) };
  }
  return { first: null, harness: valueOf(v, archon, "harness"), at: of(archon) };
}

const CONTEXT = {
  aeon: "When the session reaches this size, the harness replaces the earlier messages with a summary.",
  archon: "The archon continues the same session each time it wakes. When the session reaches this size, the archon writes a note about its unfinished work, and its next wake starts a new session from that note.",
};

function HARNESS(v, archon) {
  const { isAeon, full_name: role } = archon;
  const { first, harness, at } = runsOn(v, archon);
  const own = key => first && !isAeon ? valueOf(v, archon, key) : null;
  const limit = own("context_limit") ?? (harness && v.value(null, ["harnesses", harness, "context_limit"])) ?? CONTEXT_LIMIT;
  // egregore needs a harness in each entry, so the one of an archon with fallbacks has no default to go back to.
  const isFixed = v.slotsOf(role).length > 1;
  return [
    at("Harness", "harness", "menu", "", { of: first ? HARNESSES : [["", "Any"], ...HARNESSES], isFixed }),
    harness && at("Model", "model", "model", "", modelRow(v, harness)),
    isAeon ? s("Effort", ["aeon", "effort"], "menu", "", { of: EFFORT }) : at("Effort", "effort", "menu", own("effort") ?? "", { of: EFFORT }),
    (first || !isAeon) && at("Context limit", "context_limit", "num", limit, { ...contextLimit(harness), unit: "k tokens", help: isAeon ? CONTEXT.aeon : CONTEXT.archon }),
    (first || !isAeon) && s("Fallbacks", ["role_slots"], "chain", null, {
      role, fields: fallbackFields(v), add: () => addFallback(v, archon), remove: slot => removeFallback(v, archon, slot),
      help: isAeon ? "If the harness or model of the aeon reaches a usage limit, egregore starts the aeon on the first fallback that is available." : "If the harness or model reaches a usage limit, the archon wakes on the first fallback that is available.",
    }),
    first && at("Mode", "mode", "text", null, { help: `A mode of the harness that ${isAeon ? "the aeon" : "the archon"} runs in. The names differ by harness.` }),
    !isAeon && of(archon)("Keep the session ready for", "idle_ttl_secs", "num", 3000, { x: 60, by: 5, unit: "min", help: "After a turn, the archon's process stays loaded this long, so that the next wake starts sooner. At 0, the process ends with the turn." }),
  ].filter(Boolean);
}

const CHOICE = ["harness", "model", "effort", "context_limit"];

// Adds an entry after the others. An archon without entries first gets one with its own choice, which the fallback follows.
export function addFallback(v, archon) {
  const role = archon.full_name;
  // egregore refuses an entry whose harness has no table, so those that have one come first.
  const configured = v.names(null, ["harnesses"]);
  const harnesses = HARNESSES.map(([id]) => id).sort((a, b) => configured.includes(b) - configured.includes(a));
  if (!v.slotsOf(role).length) {
    const own = CHOICE.map(key => [key, valueOf(v, archon, key)]).filter(([, value]) => value);
    v.addSlot({ role, harness: harnesses[0], ...Object.fromEntries(own), ...SLOTS });
  }
  const used = v.slotsOf(role).map(slot => slot.fields.harness);
  v.addSlot({ role, harness: harnesses.find(id => !used.includes(id)) ?? harnesses[0], ...SLOTS });
}

// Removes a fallback. Without any, the choice of an archon goes back to its own settings, which cannot hold a mode.
export function removeFallback(v, archon, slot) {
  v.removeSlot(slot);
  const [first, ...rest] = v.slotsOf(archon.full_name);
  if (archon.isAeon || rest.length || first.fields.mode) return;
  v.removeSlot(first);
  for (const key of CHOICE) if (first.fields[key]) v.setArchon(archon, [key], first.fields[key]);
}

// Triggers --------------------------------------------------------------------

const AEON_TRIGGERS = v => [
  s("Check on work every", ["aeon", "watch_minutes"], "num", 15, { unit: "min", by: 5, least: 1 }),
  s("When an item needs you", [...NOTIFY, "action"], "pick", "", {
    of: [["", "Do nothing"], ["peek", "Show the aeon"], ["focus", "Switch to the aeon"]], put: action => setNotify(v, action),
    help: "When a new item in the inbox waits for your answer, egregore can bring up the aeon's terminal. Show the aeon leaves you where you are. Switch to the aeon moves you to its terminal.",
  }),
];

// The table cannot be without its key.
function setNotify(v, action) {
  if (!action) return v.removeTable(null, NOTIFY);
  v.keep(v.target(null, NOTIFY));
  v.set(null, [...NOTIFY, "action"], action);
}

const minutes = (at, name, key, def, help) => at(name, `wake.${key}`, "num", def, { x: 60, by: 5, unit: "min", help });

function TRIGGERS(v, archon) {
  if (archon.isAeon) return AEON_TRIGGERS(v);
  const at = of(archon);
  const watches = Boolean(valueOf(v, archon, "watch.factory.events")?.length);
  const set = key => value => v.setArchon(archon, key.split("."), value);
  return [
    at("Wake on events", "watch.factory.events", "some", [], { none: "None", of: EVENTS, put: events => events?.length ? set("watch.factory.events")(events) : v.removeArchonTable(archon, WATCH), help: "The events cover only the agents that egregore starts, and the pull requests that those agents open. Your messages and mentions also wake the archon." }),
    watches && archon.project === null && at("Projects to watch", "watch.factory.repos", "some", [], { none: "All", of: projects(v), put: orUnset(set("watch.factory.repos")) }),
    at("Wake every", "schedule.every_minutes", "num", null, { none: "Off", unit: "min", by: 15, least: 1 }),
    at("Wake each day at", "schedule.daily_hours", "hours", []),
    watches && at("Event priority", "watch.factory.priority", "pick", "waking", { of: [["waking", "Wake the archon"], ["passive", "Wait for the next wake"]] }),
    minutes(at, "Collect messages for", "settle_secs", 600, "After a message or an event arrives, the archon waits this long for more, so that several cause one wake. Your messages wake it at once."),
    minutes(at, "Wait at most", "max_wait_secs", 2700, "While more messages keep arriving, the archon wakes after this time."),
    minutes(at, "Pause after a reply", "pairwise_base_secs", 1200, "After the archon answers another agent, the next message of that agent on the same thread waits this long. The pause grows with each reply, so that two agents do not keep waking each other."),
    minutes(at, "End the pause after", "pairwise_reset_secs", 21600, "When a thread is quiet for this long, the pause starts from the beginning again."),
    at("Tries after a failure", "wake.max_retry_attempts", "num", 3, { help: "When a turn fails or reaches a usage limit, egregore wakes the archon again at most this many times for the same messages." }),
    minutes(at, "Second try after", "reoffer_after_secs", 2700, "When a turn ends without an answer to a message, the message wakes the archon once more after this time."),
    minutes(at, "No second try after", "reoffer_window_secs", 7200, "A message that is older than this gets no second try."),
    at("Second tries per day", "wake.max_reoffers_per_day", "num", 12),
  ].filter(Boolean);
}

// Limits ----------------------------------------------------------------------

function LIMITS(v, archon) {
  const at = of(archon);
  const codes = Boolean(valueOf(v, archon, "implement_in")?.length);
  const share = (key, def) => v.value(null, [key]) ?? def;
  return [
    at("Wakes by other agents", "agent_wakes_per_day", "num", 20, { unit: "per day", by: 5, help: "When other agents have woken the archon this many times in one day, their messages wait until the next day. Your messages, events, and the schedule still wake it. At 0, there is no limit." }),
    codes && at("Open pull requests", "open_pull_requests", "num", 3, { unit: "at once", least: 1, help: "When this many of its pull requests are open, the archon can still change them. It cannot open another until one merges or closes." }),
    at("CPU rate limit", "cpu_share", "pct", share("cpu_share", 0.75), { least: 5, help: "The archon, and the builds and tests that it starts, use at most this part of the CPU of the computer. When they reach it, they run slower." }),
    at("Memory rate limit", "memory_share", "pct", share("memory_share", 0.5), { least: 10, help: "The archon, and the builds and tests that it starts, use at most this part of the memory of the computer. When they reach it, the system stops a build or test, and egregore tells the archon why. The archon knows all of these limits when it wakes. The limits that all agents share are in Config, under Daemon." }),
  ].filter(Boolean);
}

// Access ----------------------------------------------------------------------

const AFTER = "The pull requests go through CI and review triage, as they do for every other agent.";

function codeRow(v, archon) {
  const at = of(archon);
  const { project } = archon;
  const set = projects => v.setArchon(archon, ["implement_in"], projects);
  const codes = Boolean(valueOf(v, archon, "implement_in")?.length);
  if (project === null) {
    return at("Open pull requests", "implement_in", "some", [], { none: "Off", of: projects(v), put: orUnset(set),
      help: codes ? `The archon can write code in the selected projects. For each pull request, it gets a new worktree of that project. ${AFTER}` : "The archon does not write code. Select a project to let the archon open pull requests there." });
  }
  const name = v.shortName(project);
  return at("Open pull requests", "implement_in", "flag", false, { as: ({ value }) => Boolean(value?.length), put: on => set(on ? [project] : null),
    help: codes ? `The archon can write code in ${name}. For each pull request, it gets a new worktree. ${AFTER}` : `The archon can read ${name}, but does not write code.` });
}

const APPROVED = ["read_only_paths", "swarm_grants"];
const approvalKey = (archon, key) => ["projects", archon.project, "archons", archon.name, key];
const isOnHost = path => path.startsWith("/") || path.startsWith("~/");
const covers = (folder, path) => path === folder || path.startsWith(`${folder.replace(/\/$/, "")}/`);

// What the machine config must approve for an archon of a project to have `list`, and does not approve yet.
function unapproved(v, archon, key, list) {
  const approved = v.value(null, approvalKey(archon, key)) ?? [];
  if (key === "swarm_grants") return list.filter(grant => !approved.includes(grant));
  const root = v.livePlace(archon.project)?.root;
  return list.filter(path => isOnHost(path) && !covers(root, path) && !approved.some(folder => covers(folder, path)));
}

export const needsApproval = (v, archon) => archon.project !== null && APPROVED.some(key => unapproved(v, archon, key, valueOf(v, archon, key) ?? []).length > 0);

export function approve(v, archon) {
  for (const key of APPROVED) approveList(v, archon, key, valueOf(v, archon, key) ?? []);
}

// Makes the approval cover `list`, and drops from it what `list` no longer asks for.
function approveList(v, archon, key, list) {
  const approved = v.value(null, approvalKey(archon, key)) ?? [];
  const isAsked = entry => list.some(asked => key === "swarm_grants" ? asked === entry : covers(entry, asked));
  const next = [...approved.filter(isAsked), ...unapproved(v, archon, key, list)];
  v.set(null, approvalKey(archon, key), next.length ? next : null);
}

function ACCESS(v, archon) {
  const at = of(archon);
  const isGlobal = archon.project === null;
  // One save writes what a project's archon asks for and the approval of it.
  const set = key => list => {
    v.setArchon(archon, [key], list?.length ? list : null);
    if (!isGlobal) approveList(v, archon, key, list ?? []);
  };
  const isHostWritten = archon.settings.network?.source === "file" && archon.settings.network.value === "host";
  return [
    codeRow(v, archon),
    at("Read-only folders", "read_only_paths", "list", [], { hint: isGlobal ? "~/path/to/folder" : "path/to/folder", put: set("read_only_paths"),
      help: isGlobal ? "The archon can read these folders and cannot change them." : `The archon can read these folders and cannot change them. Without any, it can read all of ${v.shortName(archon.project)}. Start a path outside the project with ~/ or /. Save also approves it on this computer.` }),
    at("Permissions", "swarm_grants", "some", [], { none: "None", of: GRANTS, put: set("swarm_grants"),
      help: `The archon can do the selected actions in egregore. It can always post on the board and answer the messages in its mailbox.${isGlobal ? "" : " Save also approves them on this computer."}` }),
    at("Network", "network", "flag", true, { as: ({ value }) => (value ?? "host") === "host", put: on => v.setArchon(archon, ["network"], on ? isHostWritten ? "host" : null : on === null ? null : "none"),
      help: "Without the network, the archon cannot reach a model, on the internet or on this computer, unless its harness runs one itself. It also cannot open pull requests." }),
  ];
}

const ROWS = { instructions: INSTRUCTIONS, harness: HARNESS, triggers: TRIGGERS, limits: LIMITS, access: ACCESS };
export const rowsOf = (v, archon, part) => ROWS[part](v, archon);
