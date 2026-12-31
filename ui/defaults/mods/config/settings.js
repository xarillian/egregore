// Every page of settings, and what each row changes. Draws nothing, so tests can run it alone.
//
// A setting has a `name`, a `key` as steps, and a `type` that `controls.js` draws. `def` is what egregore does while no
// file sets a key that has no default of its own. `on: "computer"` marks a project's setting that this computer's
// config holds, and `inCi` one that review triage in CI reads from the project alone.
import { dotted } from "./values.js";

export const s = (name, key, type, def = null, more = {}) => ({ name, key: Array.isArray(key) ? key : key.split("."), type, def, ...more });

const FORGES = [["github", "GitHub"], ["gitlab", "GitLab"], ["forgejo", "Forgejo"]];
export const EFFORT = [["", "Default"], ["low", "Low"], ["medium", "Medium"], ["high", "High"], ["xhigh", "Extra high"], ["max", "Max"]];
export const HARNESSES = [["claude", "Claude Code"], ["antigravity", "Antigravity"], ["pi", "pi"]];
export const ROLES = [["aeon", "Aeon"], ["spec", "Spec"], ["implementation", "Implementation"], ["reviewer", "Adversarial review"]];
// The roles that take entries of `role_slots` on the Harnesses page. The aeon and the reviewer have pages of their own.
export const SLOTTED = ROLES.filter(([role]) => role !== "aeon" && role !== "reviewer");
const LINEAR_PRIORITIES = ["Urgent", "High", "Medium", "Low"];
const PRIORITIES = ["p0", "p1", "p2", "p3"];
export const DEFAULT_JEV = "jev-1.14.0";
// What a new harness row gets until the operator changes it.
export const CONTEXT_LIMIT = 400000;

export const harnessName = id => HARNESSES.find(([harness]) => harness === id)?.[1] ?? id;
export const forge = (v, p) => v.value(p, ["forge", "kind"]) ?? "github";
export const tracker = (v, p) => (p === null ? null : v.value(p, ["tracker", "kind"])) ?? "github";
const requestName = (v, p) => forge(v, p) === "gitlab" ? "merge request" : "pull request";
export const priorities = (v, p) => (p === null ? null : v.value(p, ["labels", "priority"])) ?? PRIORITIES;
const isLinear = (v, p) => tracker(v, p) === "linear";
// The priorities of an issue as the project's tracker names them, highest first.
export const issuePriorities = (v, p) => isLinear(v, p) ? LINEAR_PRIORITIES : priorities(v, p);

// Linear's states have two spellings. The file's own one is the one to change.
function state(v, p, name, called, def, help) {
  const nested = ["tracker", "states", name];
  return s(called, v.read(p, nested).own ? nested : ["tracker", `${name}_state`], "text", def, { help });
}

// Forgejo has no status or label that says so. egregore keeps it on this computer.
const BACKLOGS = { linear: "Todo", github: "Backlog", gitlab: "egregore:under-specified" };
const BACKLOG = (v, p) => p !== null && tracker(v, p) in BACKLOGS
  && state(v, p, "not_ready", "Backlog", BACKLOGS[tracker(v, p)], "The status that egregore gives an issue that is not ready for an agent. The issue stays there until you mark it ready.");

const GENERAL = (v, p) => [
  p !== null && s("Folder", ["projects", p, "path"], "text", null, { on: "computer" }),
  p !== null && s("Simultaneous agents", ["projects", p, "max_concurrent"], "num", null, { on: "computer", none: "No limit", least: 1, help: "The most agents that can work on this project at the same time. Spec, implementation, and repair agents count. The aeon does not, and neither do agents that wait for CI or a review." }),
  p !== null && s("Target branch", "default_branch", "text", null, { hint: "The repository's default branch", help: "Agents start from this branch, and their changes merge into it. If you do not set one, egregore uses the repository's default branch." }),
  s("Code", "forge.kind", "pick", "github", { of: FORGES }),
  forge(v, p) !== "github" && s("Code address", "forge.host", "text"),
  ...(p === null ? [] : [
    s("Issues source", "tracker.kind", "pick", "github", { of: [...FORGES, ["linear", "Linear"]] }),
    isLinear(v, p) && s("Linear team", "tracker.team_key", "text"),
    BACKLOG(v, p),
    !isLinear(v, p) && s("Priorities, highest first", "labels.priority", "order", PRIORITIES),
    s("Check before an agent stops", "verify_cmd", "cmd", [], { hint: "Command", help: "When an agent that changed files tries to stop, egregore runs this command. If it fails, the agent gets the output and keeps working." }),
    s("Check before every edit", "guard_cmd", "cmd", null, { hint: "Command", help: "Before an agent edits a file, egregore runs this command with the path of the file. If it fails, egregore refuses the edit and shows the agent the output. The command runs on every edit, so keep it fast." }),
  ]),
  s("Share Rust build output", "worktree.shared_target_dir", "flag", true, { help: "Agents share one build folder, so a new agent reuses what the others built." }),
  s("Run before removing a worktree", "worktree.teardown_cmd", "cmd", null, { hint: "docker compose down", help: "Each agent works in its own copy of the project, called a worktree. After the change is merged or closed, egregore runs this command in the worktree and then deletes it. Use it to stop what the agent left running, such as Docker containers." }),
  ...(p === null ? [] : [
    tracker(v, p) === "forgejo" && s("Issues address", "tracker.host", "text", null, { help: "The address of the Forgejo server that holds the issues. If you do not set one, egregore uses the code address." }),
    s("Maintainer", "tracker.maintainer", "text", null, { help: isLinear(v, p) ? "Your Linear email or name. Only your moves to ready count, and Linear needs this setting." : "Your login. Only your moves to ready count. If you do not set one, egregore uses the owner of the repository." }),
    isLinear(v, p) && state(v, p, "triage", "Status for issue triage", "Queued", "egregore triages issues that have this status."),
    isLinear(v, p) && state(v, p, "ready", "Status for ready issues", "Agent Queue", "egregore gives an issue this status when it passes issue triage, and starts agents on issues that have it."),
    isLinear(v, p) && state(v, p, "claimed", "Status for issues in progress", "In Progress", "egregore gives an issue this status while an agent works on it."),
    isLinear(v, p) && state(v, p, "closed", "Status for closed issues", "Done", "egregore gives an issue this status when it is finished."),
    s("Duplicate label", "labels.duplicate", "text", "duplicate", { help: "The label for an issue that the target branch already solves." }),
  ]),
  s("Show every finished issue", "graph.finished", "flag", false, { help: "The graph of issues shows every finished issue, and not only those that block an open one." }),
].filter(Boolean);

const agentName = role => role === "aeon" ? "The aeon" : ROLES.some(([known]) => known === role) ? "The agent" : "The archon";
export const ROLE = (v, p, role) => [
  s("Skills", ["agents", role, "skills"], "skills", [], { role, help: `${agentName(role)} can use these skills. ${p === null ? "egregore" : "egregore or Global"} adds the outlined ones.` }),
  s("Instruction files", ["agents", role, "context_files"], "list", [], { hint: p === null ? "~/path/to/file.md" : "path/to/file.md", help: `Paths to files that ${agentName(role).toLowerCase()} reads when it starts, in addition to the project's AGENTS.md or CLAUDE.md. ${p === null ? "Start each path with ~/ or /." : "Start each path from the project's folder."}` }),
  s("MCP servers", ["agents", role, "user_mcp_servers"], "servers", [], { role, help: `${agentName(role)} can use these MCP servers. The list shows the servers that you set up in a harness. To set up another one here, select New server.` }),
];
// Settings for one role that the prototype does not have.
export const ROLE_MORE = role => [
  s("Skills to leave out", ["agents", role, "exclude_skills"], "list", [], { hint: "~/.claude/skills/name", help: `Skills, or folders of skills, that ${agentName(role).toLowerCase()} does not get although a list above gives them.` }),
  s("Name the model in commits", ["agents", role, "model_attribution"], "flag", false, { help: `Commits and pull requests of ${agentName(role).toLowerCase()} can name the model that wrote them.` }),
  s("Expect no extra context", ["agents", role, "no_context"], "flag", false, { help: "egregore logs a warning when an agent gets nothing but what egregore gives every agent. This setting turns the warning off." }),
  s("Claude Code settings", ["agents", role, "claude", "settings"], "toml", {}, { help: "Settings for Claude Code as TOML, such as `enabledPlugins`. They go on top of those from egregore." }),
  s("Antigravity settings", ["agents", role, "antigravity", "settings"], "toml", {}, { help: "Settings for Antigravity as TOML, such as `plugins`. They go on top of yours." }),
  s("Antigravity hooks file", ["agents", role, "antigravity", "hooks"], "text", null, { help: "A file of hooks that egregore adds to your Antigravity hooks." }),
  s("pi extensions", ["agents", role, "pi", "extensions"], "list", [], { hint: "npm:package", help: "Extensions that pi loads in addition to your own." }),
];

// Commands differ by harness, so each harness has its own steps.
function selfReview(v, p, harness) {
  const it = s("Self-review", "review.self", "flag", true, { help: "When enabled, the implementation agent does these steps in order before its change opens for review, and fixes what each step finds. Each harness has its own steps, because their commands differ." });
  if (v.value(p, ["review", "self"]) === false) return [it];
  const shown = harness ?? v.slots().find(slot => slot.fields.role === "implementation")?.fields.harness ?? "claude";
  const passes = v.value(p, ["review", "passes", shown]) ?? [];
  return [it,
    s("Harness", ["review", "passes"], "tabs", shown, { of: HARNESSES }),
    s("Steps", ["review", "passes", shown], "order", [], { hint: "Command or instruction" }),
    p !== null && shown === "claude" && passes.some(step => step.startsWith("/code-review"))
      && s("Deeper review for", "review.thorough_priorities", "some", priorities(v, p).slice(0, 1), { of: priorities(v, p).map(name => [name, name]), none: "None", help: "If an issue has one of these priorities, Claude Code runs `/code-review xhigh` in place of the level above." }),
  ].filter(Boolean);
}

// Who reviews the changes of each harness while no file says.
const REVIEWED_BY = { claude: "antigravity", antigravity: "claude", pi: "claude" };
const reviewerOf = (v, p, author) => v.value(p, ["adversarial_review", author, "by"]) ?? REVIEWED_BY[author];
const usesRandom = (v, p) => HARNESSES.some(([author]) => reviewerOf(v, p, author) === "random");

// The settings of who reviews the changes of `author`, a harness, as the cells of a table row.
export function reviewerCells(v, p, author) {
  const key = name => ["adversarial_review", author, name];
  const by = reviewerOf(v, p, author);
  // Global chose its model for Global's reviewer.
  const isAnother = p !== null && by !== reviewerOf(v, null, author);
  return [
    s("Reviewed by", key("by"), "menu", REVIEWED_BY[author], {
      of: [...HARNESSES, ["random", "Random"]],
      // A model belongs to the harness that it was chosen for.
      put: value => { v.set(p, key("by"), value); v.set(p, key("model"), null); },
    }),
    s("Model", key("model"), by === "random" ? "blank" : "model", "", {
      from: by, falls: v.value(null, ["harnesses", by, "default_model"]), as: ({ value, fromGlobal }) => fromGlobal && isAnother ? null : value,
    }),
  ];
}

// The harnesses that implement issues.
function implementers(v) {
  const entries = v.slotsOf("implementation");
  const runs = harness => !entries.length || entries.some(({ fields }) => fields.harness === harness && (fields.daytime_slots > 0 || fields.nighttime_slots > 0));
  return HARNESSES.map(([harness]) => harness).filter(harness => hasSlots(v, harness) && runs(harness));
}

// A warning for each harness whose changes nobody can review yet.
export const missingReviewers = (v, p) => implementers(v).map(author => [harnessName(author), reviewerOf(v, p, author)])
  .filter(([, by]) => by !== "random" && !hasSlots(v, by))
  .map(([author, by]) => `${harnessName(by)} cannot review changes by ${author} yet, because ${harnessName(by)} has no slots. Set them in Global, under Harnesses.`);

const harnessOf = pair => pair.slice(0, pair.indexOf(":"));
// A pair that `random` picks from, such as `pi:kimi/latest`, in words.
export function pairName(pair) {
  const model = pair.slice(pair.indexOf(":") + 1);
  return `${harnessName(harnessOf(pair))}, ${model ? model.split("/").pop() : "default model"}`;
}

function skippedByRandom(v, p) {
  const pairs = v.value(p, ["adversarial_review", "random"]) ?? [];
  const idle = [...new Set(pairs.map(harnessOf))].filter(harness => !hasSlots(v, harness)).map(harnessName);
  return idle.length ? `Random skips ${idle.join(" and ")} until you give ${idle.length > 1 ? "them" : "it"} slots in Global, under Harnesses.` : null;
}

const ADVERSARIAL = (v, p) => [
  s("Adversarial review", "adversarial_review.enabled", "flag", false, { help: "When enabled, a second agent reviews each change before it opens for review. The implementation agent considers each finding and decides what to change." }),
  ...(v.value(p, ["adversarial_review", "enabled"]) ? [
    s("Reviewed by", [], "reviewers"),
    usesRandom(v, p) && s("Random picks from", "adversarial_review.random", "pairs", [], { warning: skippedByRandom(v, p), help: "For each review, egregore picks one of these models at random. If the list is empty, it picks from the default models of the harnesses that have slots." }),
    s("Reviews per change", "adversarial_review.reviews", "num", 1, { least: 1, help: "If this is more than 1, the change goes back to adversarial review after the implementation agent has considered the findings. The reviews end early if one finds nothing." }),
    s("Steps", "adversarial_review.steps", "order", [], { hint: "Instruction", help: "The reviewer does these steps in order." }),
    ...ROLE(v, p, "reviewer"),
    ...ROLE_MORE("reviewer"),
  ].filter(Boolean) : []),
];

// Each stage has its own thresholds, highest first. The last one catches every confidence below the others.
const STAGES = {
  issues: { table: "triage", noun: "an issue", of: [["pass", "Start"], ["ask", "Ask you"], ["fail", "Fail"]] },
  review: { table: "review", inCi: true, noun: "a change", of: [["pass", "Pass"], ["fix", "Send back to the agent"], ["hold", "Hold"]] },
  lints: { table: "lint", inCi: true, noun: "a change", of: [["pass", "Pass"], ["warn", "Warn"], ["fail", "Fail"], ["hold", "Hold"]] },
};
const CONFIDENCE = stage => {
  const { table, noun, ...more } = STAGES[stage];
  const [one, outcome] = stage === "lints"
    ? ["lint", "If a lint fails, CI fails and an agent fixes the change. A warning does not fail CI."]
    : ["rule", "If the rules lead to different results, the strictest one applies."];
  return s("Confidence", [table, "thresholds"], "levels", [], { ...more, help: `For each ${one}, the judge gives its confidence that ${noun} passes. The highest threshold that the confidence reaches decides what happens. ${outcome}` });
};

// The backend of a judge while no file names one: a local model when this computer has a default one, or else Jev.
function firstBackend(v, p, table) {
  const own = table === "lint" ? v.value(p, ["classifier", "backend"]) : null;
  return own ?? (v.value(null, ["decision", "default"]) ? "local" : "jev");
}
export const judge = (v, p, table) => v.value(p, [table, "backend"], table === "lint") ?? firstBackend(v, p, table);

function JUDGE(v, p, table, help) {
  const inCi = table === "lint";
  const first = key => table === "lint" ? v.value(p, ["classifier", key]) : null;
  const on = judge(v, p, table);
  return [
    s("Judge", [table, "backend"], "pick", firstBackend(v, p, table), { inCi, of: [["jev", "Jev"], ["local", "Local model"], ["harness", "An agent"], ["none", "Off"]], help }),
    on === "jev" && s("Jev version", [table, "model"], "model", null, { inCi, from: "jev", falls: first("model") ?? DEFAULT_JEV }),
    on === "local" && s("Local model", "decision.default", "go", null, { on: "computer", to: "decision" }),
    on === "harness" && s("Command", [table, "command"], "cmd", first("command") ?? ["claude", "-p"], { inCi }),
    on === "harness" && s("Votes per question", [table, "samples"], "num", first("samples") ?? 3, { inCi, least: 1 }),
  ].filter(Boolean);
}

const ISSUES = (v, p) => {
  const onFail = v.value(p, ["triage", "on_fail"]) ?? "move_and_comment";
  return [
    ...JUDGE(v, p, "classifier", judge(v, p, "classifier") === "none" ? "Without a judge, egregore skips the project's rules. An issue still fails if its Open section lists a question, or if its type is not for code work." : "The judge decides whether an issue meets each rule. Review triage uses the same judge."),
    CONFIDENCE("issues"),
    s("When an issue fails", "triage.on_fail", "pick", "move_and_comment", {
      of: [["move_and_comment", "Move and comment"], ["move", "Move"], ["comment", "Comment"], ["none", "Nothing"]],
      help: {
        move_and_comment: "egregore takes the issue out of the queue and comments with the reasons.",
        move: "egregore takes the issue out of the queue. Only the daemon log gives the reasons.",
        comment: "egregore comments with the reasons and does not change the issue's status.",
        none: "egregore does not change the issue, and checks it again the next time it looks for work. Only the daemon log gives the reasons.",
      }[onFail],
    }),
    s("GitHub environment", "triage.environment", "text", "Triage", { help: "The GitHub Actions environment that holds the Jev key, for triage that runs in CI." }),
  ];
};

export const approver = (v, p) => v.value(p, ["spec", "approval"]) ?? "aeon";

export const APPROVAL = (v, p) => s("Spec approval", "spec.approval", "pick", "aeon", {
  of: [["aeon", "Aeon"], ["operator", "You"], ["both", "Both"]],
  help: {
    aeon: "Implementation begins after the aeon approves the spec.",
    operator: "Implementation begins after you approve the spec in the inbox.",
    both: "The aeon reviews the spec. If approved, the spec goes to your inbox for review.",
  }[approver(v, p)],
});

const SPEC = (v, p) => [
  s("Spec-driven development", "spec.enabled", "flag", false, { help: "When enabled, an ephemeral agent writes a specification file for an implementation agent to follow. Implementation begins after the spec is approved." }),
  ...(v.value(p, ["spec", "enabled"]) ? [
    APPROVAL(v, p),
    ...ROLE(v, p, "spec"),
    s("Folder for spec files", "spec.dir", "text", ".agents/specs", { help: "The folder in the agent's worktree that holds the spec file. Git ignores it." }),
    ...ROLE_MORE("spec"),
  ] : []),
];

const REVIEW = (v, p) => [
  s("Runs", "review.runs", "pick", "daemon", { of: [["daemon", "On this computer"], ["ci", "In CI"]] }),
  s("Largest change", "review.max_diff_lines", "num", 500, { inCi: true, unit: "lines", by: 100 }),
  s("Lines not counted", "review.size_exclude", "list", [], { inCi: true }),
  CONFIDENCE("review"),
  p !== null && s("Extra rules command", "review_rules_cmd", "cmd"),
].filter(Boolean);

const LINTS = (v, p) => [
  ...JUDGE(v, p, "lint"),
  ...(judge(v, p, "lint") === "none" ? [] : [
    s("If the judge fails", "lint.fallback", "pick", "none", { inCi: true, of: [["none", "Skip the lints"], ["local", "Use the local model"]] }),
    CONFIDENCE("lints"),
    s("Runs", "lint.run", "pick", "both", { inCi: true, of: [["before", `Before ${p === null ? "pull or merge request" : requestName(v, p)}`], ["ci", "In CI"], ["both", "Both"]] }),
    s("Files to skip", "lint.exclude", "list", [], { inCi: true, hint: "**/fixtures/**" }),
  ]),
];

function SNAGS(v, p) {
  const files = v.value(p, ["snags", "file_issues"]) === true;
  const to = v.value(p, ["snags", "target"]) ?? "tracker";
  const names = to === "linear" || to === "tracker" && isLinear(v, p) ? LINEAR_PRIORITIES : priorities(v, p);
  // The project's file cannot see the priorities of another repository, so egregore counts in its own list there.
  const nth = n => (to === "github" ? PRIORITIES : names)[Math.min(n, names.length - 1)];
  const of = names.map(name => [name, name]);
  const post = s("Post snags as issues", "snags.file_issues", "flag", false, { help: "A snag is a problem that an agent reports while it works, such as a broken tool or an outdated document. egregore records every snag on this computer. If this is on, egregore also files each one as an issue." });
  if (!files) return [post];
  return [
    post,
    s("Send to", "snags.target", "pick", "tracker", {
      of: [["tracker", "This project"], ["github", "A GitHub repository"], ["linear", "A Linear team"], ["ledger", "Keep here"]],
      help: `${{
        tracker: "egregore files each snag as an issue in this project.", github: "egregore files each snag as an issue in a GitHub repository.",
        linear: "egregore files each snag as an issue in a Linear team.", ledger: "egregore records snags on this computer and does not file issues.",
      }[to]}`,
    }),
    to === "github" && s("Repository", "snags.repo", "text", null, { help: "The owner and name of the repository, such as xarillian/egregore." }),
    to === "linear" && s("Linear team", "snags.team_key", "text", null, { help: "The prefix of the team's issue IDs, such as ENG in ENG-12." }),
    to === "linear" && s("Linear project", "snags.project", "text", null, { help: "A project in the team. If this is empty, the issues belong to no project." }),
    // Each project names its own priorities, so Global has none to offer.
    p !== null && to !== "ledger" && s("Priority of a repair", "snags.repair_priority", "pick", nth(1), { of, help: "A repair fixes something broken, such as a command that fails." }),
    p !== null && to !== "ledger" && s("Priority of an improvement", "snags.improvement_priority", "pick", nth(2), { of, help: "An improvement is for something that works but could be better, such as a task with unnecessary steps." }),
  ].filter(Boolean);
}

const actsAsApp = v => (v.value(null, ["identity"]) ?? (v.value(null, ["github_app", "app_id"]) ? "servitor" : "operator")) === "servitor";

// A row of its own, because the stall watch in the workflow shows it too.
export const ASK_AFTER_STALLS = s("Ask after stalls", "max_session_stalls", "num", 2, { least: 1, help: "If an agent stops making progress and a nudge does not help, egregore restarts its session. When the same session has stalled this many times, egregore stops it and asks you how the work goes on." });

const DAEMON = v => [
  s("Poll", "poll_interval_secs", "num", 300, { unit: "s", by: 60, least: 1, help: "The daemon waits this long between checks of your projects. Each check reads the issues, pull requests, and CI, and starts agents for the work that is ready." }),
  s("Harness cooldown", "default_cooldown_minutes", "num", 30, { unit: "min", by: 5, help: "When a harness reaches its usage limit, egregore starts no agents on it until the limit resets. If the harness does not say when that is, egregore waits this long." }),
  ASK_AFTER_STALLS,
  s("CPU rate limit", "cpu_share", "pct", 0.75, { least: 5, help: "All agents, and the builds and tests that they start, share this part of the CPU of the computer. When they reach it, they run slower. Each agent knows this limit when it starts." }),
  s("Memory rate limit", "memory_share", "pct", 0.5, { least: 10, help: "All agents, and the builds and tests that they start, share this part of the memory of the computer. When they reach it, the system stops a build or test, egregore tells its agent why, and no agent starts until memory is free. Each agent knows this limit when it starts." }),
  s("Keep awake", "keep_awake", "pick", "computer", {
    of: [["off", "Off"], ["computer", "Computer"], ["screen", "Computer and screen"]],
    help: {
      off: "The computer can sleep while agents work, and the agents stop until it wakes.",
      computer: "The computer does not sleep while agents work. The screen can still turn off and lock.",
      screen: "The computer does not sleep while agents work, and the screen does not turn off or lock.",
    }[v.value(null, ["keep_awake"]) ?? "computer"],
  }),
  s("Act as", "identity", "pick", actsAsApp(v) ? "servitor" : "operator", {
    of: [["servitor", "Its own GitHub App"], ["operator", "You"]],
    help: actsAsApp(v) ? "The issues, pull requests, and comments of the daemon and its agents appear under the name of the GitHub App. In Linear, they appear under the name of the Linear app." : "The daemon and its agents use your GitHub and Linear accounts. Their issues, pull requests, and comments appear under your name.",
  }),
  s("Time to undo", "undo_secs", "num", 8, { unit: "s", least: 5, most: 10, help: "The daemon waits this long before it applies an answer that you give in the window, so that you can take it back." }),
  s("Terminal opens on", "interface.show", "pick", "daemon", { of: [["daemon", "The daemon"], ["aeon", "The aeon"]], help: "What you see first when you run `egregore` in a terminal." }),
  s("Terminal colors", "interface.interface_mode", "pick", "auto", { of: [["day", "Day"], ["night", "Night"], ["auto", "Like the terminal"]] }),
];

// The page draws the keys above these rows.
const KEYS = v => actsAsApp(v) ? [
  s("GitHub App ID", "github_app.app_id", "id"),
  s("GitHub installation ID", "github_app.installation_id", "id"),
  s("GitHub private key file", "github_app.private_key_path", "text"),
] : [];

function DECISION(v) {
  const names = v.names(null, ["decision", "models"]);
  return [
    s("Model", "decision.default", "pick", null, { of: [[null, "None"], ...names.map(name => [name, name])], help: "Triage and lints use this model where the judge is a local model. A project that names no judge uses it too." }),
    ...names.flatMap(name => [
      s(name, [], "head", null, { remove: ["decision", "models", name] }),
      s("Model file", ["decision", "models", name, "path"], "text"),
      s("Command", ["decision", "models", name, "command"], "cmd", ["chorus-decide"], { help: "The command that runs the model. egregore adds the path of the model file at the end." }),
    ]),
    s("Add a model", ["decision", "models"], "named", null, { hint: "Name", first: name => ["decision", "models", name, "path"] }),
  ];
}

function LOCAL(v) {
  return [
    ...v.names(null, ["strata"]).flatMap(name => {
      const at = (called, key, type, def, more) => s(called, ["strata", name, key], type, def, more);
      return [
        s(name, [], "head", null, { remove: ["strata", name] }),
        at("Start command", "serve", "cmd"),
        at("Address", "base_url", "text", "http://127.0.0.1:8080"),
        at("Wait for it to start", "ready_timeout_secs", "num", 300, { unit: "s", by: 60 }),
        at("Free memory it needs", "min_free_ram_gib", "num", 12, { unit: "GiB" }),
        at("Stop when unused for", "idle_stop_minutes", "num", 30, { unit: "min", by: 5 }),
        at("Stop command", "stop", "cmd", null, { help: "The command that stops a server that egregore started. Without one, egregore leaves the server running." }),
      ];
    }),
    s("Add a model", ["strata"], "named", null, { hint: "llama.cpp/name", first: name => ["strata", name, "serve"], help: "The model as a harness names it: the provider, a slash, and the model." }),
  ];
}

// The settings of a harness, as the cells of a table row.
export const harnessCells = harness => {
  const at = (name, key, type, def, more) => s(name, ["harnesses", harness, key], type, def, more);
  return [
    at("Default model", "default_model", "model", "", { from: harness }),
    at("Effort", "default_effort", "menu", "", { of: EFFORT }),
    at("Context limit", "context_limit", "num", CONTEXT_LIMIT, contextLimit(harness)),
    at("Slots (Day)", "daytime_slots", "num", null, { none: "–" }),
    at("Slots (Night)", "nighttime_slots", "num", null, { none: "–" }),
    at("Nudge after", "stall_minutes", "num", 30, { unit: "min", by: 5 }),
  ];
};

// Claude Code accepts no limit under 100,000 tokens.
export const contextLimit = harness => ({ unit: "k", x: 1000, by: 50, least: harness === "claude" ? 100000 : 50000, most: 1000000 });

// The settings of one entry of `role_slots`, as the cells of a table row.
export function slotCells(v, slot) {
  const { harness } = slot.fields;
  const at = (name, key, type, def, more) => s(name, ["role_slots", slot.index, key], type, def, { ...more, slot, field: key });
  return [
    at("Harness", "harness", "menu", null, { of: HARNESSES }),
    at("Model", "model", "model", "", { from: harness, falls: v.value(null, ["harnesses", harness, "default_model"]) }),
    at("Effort", "effort", "menu", "", { of: EFFORT }),
    at("Context limit", "context_limit", "num", v.value(null, ["harnesses", harness, "context_limit"]) ?? CONTEXT_LIMIT, contextLimit(harness)),
    at("Slots (Day)", "daytime_slots", "num", null, { none: "–" }),
    at("Slots (Night)", "nighttime_slots", "num", null, { none: "–" }),
  ];
}

export const hasSlots = (v, harness) => ["daytime_slots", "nighttime_slots"].some(key => v.value(null, ["harnesses", harness, key]) > 0);

// Lists of paths, one to a line of a file.
const GUARD = [
  s("Agents cannot edit", [], "file", null, { file: ".agents/guardrails" }),
  s("You review every change", [], "file", null, { file: ".agents/protected" }),
];

// What the Confidence of one rule or lint changes in its file.
export function ruleRows(v, p, file) {
  const at = (name, key, type, def, more) => s(name, [key], type, def, { ...more, rule: file });
  const { table, inCi, of } = STAGES[file.kind];
  return [
    at("Confidence", "thresholds", "levels", v.value(p, [table, "thresholds"], inCi) ?? [], { of }),
    file.kind === "lints" && at("Files", "files", "list", [], { hint: "crates/**/*.rs", help: "This lint judges only these files. If the list is empty, it judges every file in the change." }),
  ].filter(Boolean);
}

const page = (id, name, more = {}) => ({ id, name, ...more });
const step = (id, name, who, set, more = {}) => page(id, name, { who, set, ...more });

const WORKFLOW = [
  page("flow", "Overview", { title: "Workflow" }),
  step("issues", "Issue triage", "egregore", ISSUES, { rules: "issues" }),
  step("spec", "Spec", "agent", SPEC),
  step("build", "Implementation", "agent", (v, p, ui) => [...ROLE(v, p, "implementation"), ...selfReview(v, p, ui?.harness), ...ROLE_MORE("implementation")]),
  step("adversarial", "Adversarial review", "agent", ADVERSARIAL),
  step("ci", "CI repair", "agent", () => [s("Wait before repairing", "ci.repair_delay_minutes", "num", 10, { unit: "min", by: 5 }), s("Attempts", "ci.max_repair_attempts", "num", 2)]),
  step("review", "Review triage", "egregore", REVIEW, { rules: "review" }),
  step("merge", "Merge", "egregore", () => [s("Merge passing changes", "review.auto_merge", "pick", "off", { of: [["off", "Never"], ["squash", "Squash"], ["merge", "Merge"], ["rebase", "Rebase"]] })]),
  page("lints", "Lints", { set: LINTS, rules: "lints" }),
];
const LIBRARY = [page("skills", "Skills"), page("commands", "Commands")];
const TEMPLATES = page("templates", "Templates");
const PLACEHOLDERS = page("placeholders", "Placeholders");

const PROJECT_GROUPS = [
  ["Project", [page("project", "General", { set: GENERAL }), page("snags", "Snags", { set: SNAGS }), page("guard", "Protected files", { set: () => GUARD })]],
  ["Workflow", WORKFLOW],
  ["Library", [...LIBRARY, page("files", "Agent files"), TEMPLATES, PLACEHOLDERS]],
];
const GLOBAL_GROUPS = [
  ["Agents", [page("agents", "Harnesses")]],
  // Rules are files of a project.
  ["Workflow", WORKFLOW.map(({ rules: _, ...shown }) => shown)],
  ["Projects", [page("project", "General", { set: GENERAL }), page("snags", "Snags", { set: SNAGS })]],
  ["Library", [...LIBRARY, TEMPLATES, page("prompts", "Prompts"), PLACEHOLDERS]],
  ["Models", [page("decision", "Decision model", { set: DECISION }), page("models", "Local models", { set: LOCAL })]],
  ["System", [
    page("daemon", "Daemon", { set: DAEMON }),
    page("hours", "Day and night", { set: () => [s("Day starts", "schedule.daytime_start_hour", "hour", 8), s("Night starts", "schedule.daytime_end_hour", "hour", 22)] }),
    page("keys", "Keys", { set: KEYS }),
    page("sandbox", "Sandbox", { set: () => [s("Read-only for every agent", "sandbox.read_only", "lines", [])] }),
  ]],
];

export const groups = p => p === null ? GLOBAL_GROUPS : PROJECT_GROUPS;
export const pages = p => groups(p).flatMap(([, list]) => list);
export const groupOf = (p, id) => groups(p).find(([, list]) => list.some(page => page.id === id))?.[0];
export const rowsOf = (v, p, shown, ui) => shown.set ? shown.set(v, p, ui) : [];
export const backlogRow = BACKLOG;

// Why a page cannot do what it says, or null.
export function pageWarning(v, p, id) {
  if (p === null) return null;
  // CI reads the project's file alone.
  const own = (table, key) => {
    const { own, value } = v.read(p, [table, key]);
    return own ? value : null;
  };
  if (id === "review" && v.value(p, ["review", "runs"]) === "ci" && own("classifier", "backend") === "local") return "Review triage runs in CI, which cannot run a local model, so every review would fail. Set Runs to On this computer.";
  if (id === "lints" && own("lint", "run") !== "before" && (own("lint", "backend") ?? own("classifier", "backend")) === "local") return "CI cannot run a local model, so the lints cannot run there. Choose another judge, or set Runs to Before pull request.";
  return null;
}

// What the search finds: pages by name or group, and rows by name, page, or key.
export function search(v, p, query, ui) {
  const has = text => text.toLowerCase().includes(query);
  const agentCells = p === null ? [
    ...v.slots().filter(slot => slot.fields.role !== "aeon").flatMap(slot => slotCells(v, slot).map(cell => ({ ...cell, column: cell.name, name: `${ROLES.find(([role]) => role === slot.fields.role)?.[1] ?? slot.fields.role}, ${cell.name.toLowerCase()}` }))),
    ...HARNESSES.flatMap(([harness, name]) => harnessCells(harness).map(cell => ({ ...cell, name: `${name}, ${cell.name.toLowerCase()}` }))),
  ] : [];
  const reviewers = HARNESSES.flatMap(([author, name]) => reviewerCells(v, p, author).map(cell => ({ ...cell, name: `Changes by ${name}, ${cell.name.toLowerCase()}` })));
  // A page draws a table as one row, so the search finds the cells in its place.
  const withCells = (shown, rows) => [...rows.flatMap(row => row.type === "reviewers" ? reviewers : [row]), ...(shown.id === "agents" ? agentCells : [])];
  const rows = shown => withCells(shown, rowsOf(v, p, shown, ui)).filter(row => !["head", "named", "tabs", "blank"].includes(row.type));
  return {
    pages: pages(p).filter(shown => has(`${shown.name} ${groupOf(p, shown.id)}`)),
    rows: pages(p).map(shown => [shown, rows(shown).filter(row => has(`${shown.name} ${row.name} ${dotted(row.key)}`))]).filter(([, found]) => found.length),
  };
}
