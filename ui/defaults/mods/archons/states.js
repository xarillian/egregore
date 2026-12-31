// What the page says about each archon: what it is for, what it does now, and what can be done with it. Draws nothing, so
// tests can run it alone.
const RESERVED = ["spec", "implementation", "daemon", "operator", "swarm", "factory", "aeon"];
const MINUTE = 60000;

// The first plain line of the prompt says what an archon is for.
export function about(v, archon) {
  if (archon.isAeon) return "Talks with you and watches every agent";
  return (v.promptOf(archon) ?? "").split("\n").find(line => line.trim() && !/^\s*[#\-\d]/.test(line))?.trim() ?? "No prompt yet";
}

// Why an archon cannot be called `name`, or null. The check of the draft refuses a name that is too long.
export function refusedName(v, project, name) {
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(name)) return "Use lowercase letters, numbers, - and _.";
  if (RESERVED.includes(name)) return "egregore uses this name.";
  // The files of a removed archon are there until Save.
  const placed = v.livePlace(project)?.archons ?? [];
  return [...placed, ...v.archons(project)].some(archon => archon.name === name) ? "This name is taken." : null;
}

// What the daemon says of one archon in `read`, which is its `archons()` with the window's `terminals()`: `activity` is
// null when it does not run the archon. A daemon that ended leaves its last answer, which says nothing of now.
export function found(read, archon) {
  if (!read.running) return { activity: null, isWaking: false };
  const activity = read.archons.find(({ name }) => name === archon.full_name) ?? null;
  const waits = kind => read.changes.some(change => change.kind === kind && change.archon === archon.full_name);
  return { activity, isWaking: waits("wake") };
}

// The terminal that the session of an archon is open in. Its label tells it from every other.
export const terminalOf = (terminals, archon) =>
  terminals.find(({ state, labels }) => state === "live" && labels?.["egregore.archon"] === archon.full_name);

// Whether an archon works, for a wake of the daemon or for what you typed in its terminal, which the daemon does not know.
export function isAwake(read, archon) {
  const { activity, isWaking } = found(read, archon);
  const inTerminal = terminalOf(read.terminals, archon)?.status;
  return isWaking || ["starting", "working"].includes(activity?.state) || ["working", "blocked"].includes(inTerminal);
}

const clock = at => {
  const date = new Date(at);
  return [date.getHours(), date.getMinutes()].map(part => String(part).padStart(2, "0")).join(":");
};

// What an archon does now. `polling` is the state of the daemon, or null when none runs.
export function status(archon, read, polling, now = Date.now()) {
  if (archon.isNew) return "Not saved";
  if (isAwake(read, archon)) return "Working";
  if (polling !== "polling" && polling !== "paused") return "Asleep until the daemon starts";
  if (archon.error) return "Off";
  const { activity } = found(read, archon);
  if (!activity) return polling === "paused" ? "Starts after Play" : "Starts with the daemon's next pass";
  const at = activity.next_wake_at;
  if (at !== null) {
    const minutes = Math.max(1, Math.ceil((at - now) / MINUTE));
    return minutes < 60 ? `Wakes in ${minutes} min` : `Wakes at ${clock(at)}`;
  }
  return archon.settings["watch.factory.events"]?.value?.length ? "Asleep until the next event" : "Asleep until you message it";
}

// Why the archon cannot be woken now, or null.
export function wakeRefusal(archon, read, polling) {
  if (isAwake(read, archon)) return "It is already awake";
  if (polling === "stopped") return "The daemon is stopped";
  if (polling === null) return "The daemon is not running";
  return found(read, archon).activity ? null : "It has not started yet";
}

// Why the session of an archon without a terminal cannot be opened now, or null.
export function sessionRefusal(archon, read) {
  if (!read.running) return "The daemon is not running";
  return found(read, archon).activity ? null : "It has not started yet";
}

export function ago(at, now = Date.now()) {
  const minutes = Math.max(0, Math.round((now - at) / MINUTE));
  if (minutes < 1) return "Now";
  if (minutes < 60) return `${minutes} min`;
  return minutes < 1440 ? `${Math.round(minutes / 60)} h` : `${Math.round(minutes / 1440)} d`;
}

// Whose mark an item of the mailbox has.
export const SENDERS = { you: "You", aeon: "Aeon", agent: "Agent", egregore: "egregore" };
export const sender = role => ({ operator: "you", aeon: "aeon", archon: "agent", servitor: "agent" })[role] ?? "egregore";

const TRIGGERS = { mailbox: "Message or event", schedule: "Schedule", alarm: "Its own alarm", manual: "You", retry: "Retry", reoffer: "Second try" };
const OUTCOMES = { running: "Working", completed: "Done", failed: "Failed", rate_limited: "Usage limit", silent: "Did nothing" };

// QuickJS ignores the grouping of `toLocaleString`.
const grouped = count => String(count).replace(/\B(?=(\d{3})+$)/g, ",");

export function wakeLines({ trigger, outcome, tokens }) {
  const used = tokens ? `, ${grouped(tokens)} tokens` : "";
  return [TRIGGERS[trigger] ?? trigger, `${OUTCOMES[outcome] ?? outcome}${used}`];
}
