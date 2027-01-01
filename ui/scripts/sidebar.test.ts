import { expect, test } from "bun:test";
import { Element, element, find, load, texts } from "./test-support";

// The sidebar of a layout with pages, without a window or a core.

function store() {
  const values: Record<string, unknown> = {};
  return { values, shared: (key: string) => values[key] ?? null, setShared: (key: string, value: unknown) => { values[key] = value; } };
}

// A layout whose sidebar has pages, `width` wide.
function paged(width: number) {
  const sidebar = { id: "sidebar", size: { px: width }, hidden: false };
  const top = { id: "sidebar-top", content: { mod: "sheet-side", props: { part: "top", look: "pages" } } };
  return { sidebar, root: { id: "root", children: [sidebar, top] } };
}

async function folding(width: number) {
  const { sidebar, root } = paged(width);
  const { values, shared, setShared } = store();
  values.layout = "main";
  const run = (command: string, args: { id: string; px: number }) => {
    if (command === "layout.resize" && args.id === "sidebar") sidebar.size.px = args.px;
  };
  const bindings = { layout: () => root, layoutOptions: () => ({ sidebar_button: "rail" }), run, shared, setShared, window: () => ({ platform: "linux" }) };
  const side = await load("sheet-tabs", "sidebar.js",
    "({ SIDEBAR, defaultWidth, expanded, findNode, foldSidebar, pagesLook, sidebarChoiceKey, toggleSidebar, unfoldSidebar })", bindings);
  const Tabs = await load("sheet-tabs", "main.js", "Tabs", { ...side, ...bindings, sidebarMode: () => "rail", settings: () => ({ zoom: 1 }), View: class {} });
  const tabs = new Tabs();
  // The tab row is as wide as the window less the sidebar.
  const resize = (windowWidth: number) => {
    tabs.rowWidth = windowWidth - sidebar.size.px;
    tabs.fitSidebar(root, sidebar);
  };
  return { sidebar, side, resize, values };
}

test("the sidebar folds in a window narrower than 1100 px, and unfolds in a wider one", async () => {
  const h = await folding(252);
  h.resize(1100);
  expect(h.sidebar.size.px).toBe(252);
  h.resize(1099);
  expect(h.sidebar.size.px).toBe(54);
  h.resize(1100);
  expect(h.sidebar.size.px).toBe(252);
});

test("the person's own fold or unfold beats the window's width", async () => {
  const h = await folding(252);
  h.resize(1400);
  h.side.toggleSidebar();
  expect(h.sidebar.size.px).toBe(54);
  h.resize(900);
  h.resize(1400);
  expect(h.sidebar.size.px).toBe(54);
  h.side.toggleSidebar();
  h.resize(900);
  expect(h.sidebar.size.px).toBe(252);
});

test("a sidebar the person had folded before the window chose stays folded in a wide window", async () => {
  const h = await folding(54);
  h.resize(1400);
  expect(h.sidebar.size.px).toBe(54);
});

test("unfolding restores the width the sidebar had when it was folded", async () => {
  const h = await folding(300);
  h.side.toggleSidebar();
  expect(h.sidebar.size.px).toBe(54);
  h.side.toggleSidebar();
  expect(h.sidebar.size.px).toBe(300);
});

// 2026-12-29 at 12:00, a Tuesday, in the computer's time zone.
const NOON = new Date(2026, 11, 29, 12, 0).getTime();
class AtNoon extends Date { static now() { return NOON; } }
const HOUR = 60 * 60 * 1000;

interface Harness {
  id: string;
  limits: { window: string; group: string | null; used: number; resets_at: number | null }[];
  cooldowns: { model: string | null; until: number }[];
  tokens: { role: string; archon: string | null; output: number }[];
}
const harness = (id: string, rest: Partial<Harness> = {}): Harness => ({ id, limits: [], cooldowns: [], tokens: [], ...rest });
const limit = (window: string, used: number, resets_at: number | null = null, group: string | null = null) => ({ window, group, used, resets_at });
const claude = () => harness("claude", { limits: [limit("five_hour", 23, NOON + 2 * HOUR + 5 * 60 * 1000), limit("week", 62, NOON + 50 * HOUR)] });

const workspace = () => ({
  usage: [] as Harness[],
  read: { running: true, error: null as string | null },
  archons: { running: true, error: null, archons: [] as { name: string; state: string }[], changes: [] as { kind: string; archon: string }[] },
  pages: [{ mod: "inbox", name: "Inbox", icon: "mods/inbox/inbox.svg", count: 11, listed: true }, { mod: "archons", name: "Archons", icon: "mods/archons/archons.svg", count: 0, listed: true }],
  spaces: [{ id: "s1", name: "egregore", active: true, tabs: [{ id: "t1", name: "1" }, { id: "t2", name: "docs", named: true }] }],
  panes: [{ pane: "p1", tab: "t2", terminal: "a2", focused: true }],
  agents: [{ address: "a2", tab: "t2", status: "working", program: { name: "Claude Code" } }],
  terminals: [
    { address: "a1", state: "live", labels: { "egregore.stage": "repair", "egregore.pull_request": "#596", "egregore.title": "PR #596: Fix the suite" } },
    { address: "a3", state: "live", status: "blocked", labels: { "egregore.stage": "spec", "egregore.issue": "ENG-12" } },
    { address: "a4", state: "live", labels: { "egregore.role": "aeon" } },
    { address: "a5", state: "live", labels: { "egregore.role": "daemon" } },
    { address: "a6", state: "live", parent: "a1", labels: { "egregore.stage": "implement", "egregore.issue": "#7" } },
    { address: "a7", state: "exited", labels: { "egregore.stage": "implement", "egregore.issue": "#8" } },
  ],
});

async function sidebar(world = workspace(), focus: Record<string, unknown> = { pane: "p1", terminal: "a2" }) {
  const ran: unknown[][] = [];
  const shared: Record<string, unknown> = {};
  const scrolled: number[] = [];
  let order: string[] = [];
  let command: (value: string) => void = () => {};
  const work = await load("sheet-side", "work.js", "({ AEON, wakingArchons, workRows })");
  class SpaceList {
    pressed = null;
    rows(t: unknown, folded: boolean, spaces: any[]) {
      return spaces.map(w => folded ? (this as any).compact({ w }, t, "#000") : (this as any).row({ w, i: 0, g: null }, t, "#000", -1, spaces));
    }
    draggable(el: unknown) { return el; }
  }
  const menus = await load("sheet-side", "menus.js", "({ icon, iconButton, openMachines, paletteHint, stopPress })",
    { svg: element, h_flex: element, keys: () => [], openOverlay() {} });
  const opened: any[] = [];
  const closed: unknown[] = [];
  const usage = await load("sheet-side", "usage.js", "({ UsageRows, UsageCard })", {
    div: element, h_flex: element, v_flex: element, ScrollHandle: { new: () => ({}) }, Date: AtNoon,
    usage: () => ({ ...world.read, harnesses: world.usage }), openOverlay: (spec: unknown) => opened.push(spec),
    closeOverlay: (id: unknown) => closed.push(id), props: () => ({ overlay: "o1" }),
  });
  const bindings = {
    ...menus, UsageRows: usage.UsageRows, div: element, svg: element, h_flex: element, v_flex: element, ScrollHandle: { new: () => ({ scroll_to_item: (index: number) => scrolled.push(index) }) },
    SpaceList, current: (t: unknown) => t, shownName: (name: string) => name, spaceMark: element, ...work, archons: () => world.archons,
    shared: (key: string) => shared[key] ?? null, setShared: (key: string, value: unknown) => { shared[key] = value; },
    pages: () => world.pages, spaces: () => world.spaces, panes: () => world.panes, agents: () => world.agents, terminals: () => world.terminals,
    focused: () => focus, layout: () => null, window: () => ({ platform: "linux" }), checking: () => false,
    nextCommand: () => new Promise<string>(resolve => { command = resolve; }),
    run: (...args: unknown[]) => ran.push(args), setAgentOrder: (addresses: string[]) => { order = addresses; },
    toggleSidebar() {}, findNode: () => null,
  };
  const { PagesSidebar, openAgent } = await load("sheet-side", "pages.js", "({ PagesSidebar, openAgent })", bindings);
  const handle = { focused: false, focus() { this.focused = true; }, is_focused() { return this.focused; } };
  const cx = { focus_handle: () => handle, notify() {}, stop_propagation() {}, spawn: (fn: (context: unknown) => Promise<void>) => { fn(cx); } };
  const view = new PagesSidebar("lists", cx, false);
  const theme = new Proxy({}, { get: (_, name) => name });
  const render = (folded = false) => view.render(theme, folded) as Element;
  return {
    view, render, ran, shared, scrolled, opened, closed, cx,
    card: (id: string) => new usage.UsageCard(id, cx).render(theme) as Element,
    handle, openAgent,
    order: () => order,
    async focus() { command("focus"); await Promise.resolve(); },
    press(key: string) { render().calls.on_key_down[0]({ key, modifiers: {} }, cx); },
  };
}

test("each running agent is listed by its work, with the aeon first", async () => {
  const h = await sidebar();
  const root = h.render();
  expect(h.order()).toEqual(["a4", "a1", "a3", "a2"]);
  expect(h.order().map(address => texts(find(root, `agent-${address}`)).join())).toEqual(["aeon", "repair-596", "spec-ENG-12", "docs"]);
  expect(find(root, "agent-a1").calls.tooltip).toEqual(["PR #596: Fix the suite"]);
});

test("an archon with a terminal follows the aeon and a click shows the terminal, and one that wakes without a terminal shows its page", async () => {
  // Setup
  const world = workspace();
  const archon = (address: string, state: string, name: string) => ({ address, state, labels: { "egregore.archon": name, "egregore.title": name } });
  world.terminals.push(archon("b1", "live", "acme__app___2e-js__docs"), archon("b2", "finished", "triage"));
  world.archons.archons = [{ name: "acme__app___2e-js__docs", state: "working" }, { name: "triage", state: "sleeping" }, { name: "herald", state: "sleeping" }];
  world.archons.changes = [{ kind: "wake", archon: "triage" }, { kind: "message", archon: "herald" }];
  const h = await sidebar(world);

  // Execute
  const shown = texts(h.render());
  find(h.render(), "agent-b1").calls.on_click[0]();
  const waking = find(h.render(), "archon-row-triage");
  waking.calls.on_click[0]();
  waking.calls.on_click[0]();

  // Assert
  expect(shown.slice(shown.indexOf("Agents"))).toEqual(["Agents", "aeon", "triage", "docs", "repair-596", "spec-ENG-12", "docs"]);
  expect(find(h.render(), "agent-b1").calls.tooltip).toEqual(["acme__app___2e-js__docs"]);
  expect(h.shared["archons.open"]).toEqual({ name: "triage", at: 2 });
  expect(h.ran).toEqual([
    ["terminal.keep", { terminal: "b1", place: "tab" }], ["page.open", { name: "Archons" }], ["page.open", { name: "Archons" }],
  ]);
});

test("an archon goes by the last part of its name, with each escaped character as it is", async () => {
  // Setup
  const work = await load("sheet-side", "work.js", "workRows");
  const names = ["triage", "a__b", "acme__app__docs", "group__sub__app__docs", "acme__app___2e-js__docs", "acme_____5f-app__docs", "acme__my_app__release___5f-"];

  // Execute
  const rows = work(names.map((name, at) => ({ address: `t${at}`, state: "live", labels: { "egregore.archon": name } })), [], [], []);

  // Assert
  expect(rows.map((row: any) => row.name)).toEqual(["triage", "a__b", "docs", "docs", "docs", "docs", "release_"]);
});

test("each page shows its name and, when something waits, its count", async () => {
  const h = await sidebar();
  const root = h.render();
  expect(texts(find(root, "page-inbox"))).toEqual(["Inbox", "11"]);
  expect(texts(find(root, "page-archons"))).toEqual(["Archons"]);
  expect(texts(root)).toContain("Spaces");
});

test("a folded sidebar draws no names or headings, and each row keeps its name on hover", async () => {
  const h = await sidebar();
  const root = h.render(true);
  expect(texts(root)).toEqual(["11"]);
  for (const [id, name] of [["page-inbox", "Inbox"], ["space-s1", "egregore"], ["agent-a1", "repair-596"]]) {
    expect(find(root, id).calls.tooltip, id).toEqual([name]);
  }
});

test("a helper has a row only while it is blocked", async () => {
  // Setup
  const world = workspace();
  const helper = world.terminals.find(terminal => terminal.address === "a6")!;
  const quiet = await sidebar(world);
  quiet.render();
  const without = quiet.order();

  // Execute
  helper.status = "blocked";
  quiet.render();

  // Assert
  expect(without).not.toContain("a6");
  expect(quiet.order()).toContain("a6");
});

test("selecting an agent focuses its pane, and gives an agent without one a tab", async () => {
  const h = await sidebar();
  h.openAgent("a2");
  h.openAgent("a1");
  expect(h.ran).toEqual([["pane.focus", { terminal: "a2" }], ["terminal.keep", { terminal: "a1", place: "tab" }]]);
});

test("the keyboard starts at the current row, walks every row, and wraps", async () => {
  const h = await sidebar();
  h.render();
  await h.focus();
  expect(h.view.selected).toBe("agent:a2");
  h.press("down");
  expect(h.view.selected).toBe("page:inbox");
  h.press("down");
  h.press("down");
  expect(h.view.selected).toBe("add-space");
  h.press("down");
  expect(h.view.selected).toBe("space:s1");
  h.press("home");
  h.press("up");
  expect(h.view.selected).toBe("agent:a2");
  h.press("end");
  expect(h.view.selected).toBe("agent:a2");
});

test("Enter opens the selected page, and Escape returns to the pane", async () => {
  const h = await sidebar(workspace(), { pane: "none" });
  h.render();
  await h.focus();
  expect(h.view.selected).toBe("space:s1");
  h.press("home");
  h.press("enter");
  h.press("escape");
  h.press("right");
  expect(h.ran).toEqual([["page.open", { name: "Inbox", mod: "inbox" }], ["pane.go", { direction: "right" }], ["pane.go", { direction: "right" }]]);
});

// The width of each meter's fill under `root`.
const fills = (root: any): string[] =>
  (root?.nodes ?? []).flatMap((node: any) => [...(node?.calls?.h_full ? [node.calls.w[0]] : []), ...fills(node)]);

test("a usage row shows the limit closest to running out, whichever group it is in, between the spaces and the agents", async () => {
  // Setup
  const world = workspace();
  world.usage = [claude(), harness("antigravity", {
    limits: [limit("week", 40, null, "Gemini Models"), limit("five_hour", 71, null, "Claude and GPT models")],
  })];
  const h = await sidebar(world);

  // Execute
  const root = h.render();

  // Assert
  const [first, second] = ["usage-claude", "usage-antigravity"].map(id => find(root, id));
  expect([texts(first), fills(first), first.calls.tooltip]).toEqual(
    [["Claude Code", "62%"], ["62%"], ["Claude Code, 62% of the weekly limit used"]]);
  expect([texts(second), second.calls.tooltip]).toEqual(
    [["Antigravity", "71%"], ["Antigravity, 71% of the 5-hour limit for Claude and GPT models used"]]);
  const shown = texts(root);
  const order = ["egregore", "Usage", "Claude Code", "Antigravity", "Agents"].map(text => shown.indexOf(text));
  expect(order).toEqual([...order].sort((a, b) => a - b));
  expect(order).not.toContain(-1);
});

test("a spending limit past 100% keeps its number, and its meter stops at the end", async () => {
  const world = workspace();
  world.usage = [harness("claude", { limits: [limit("spend", 130)] })];
  const row = find((await sidebar(world)).render(), "usage-claude");
  expect([texts(row), fills(row)]).toEqual([["Claude Code", "130%"], ["100%"]]);
});

test("without a harness in use the sidebar has no Usage heading", async () => {
  expect(texts((await sidebar()).render())).not.toContain("Usage");
});

test("a harness without a source has its name alone, tokens in its card, and no row while folded", async () => {
  // Setup
  const world = workspace();
  world.usage = [claude(), harness("pi", { tokens: [
    { role: "outside", archon: null, output: 1772 }, { role: "bespoke", archon: null, output: 772 },
  ] })];
  const h = await sidebar(world);

  // Execute
  const [open, folded] = [h.render(), h.render(true)];

  // Assert
  const row = find(open, "usage-pi");
  expect([texts(row), fills(row), row.calls.tooltip]).toEqual([["pi"], [], ["pi"]]);
  expect(texts(h.card("pi"))).toEqual(["pi", "Last 7 days", "Tokens written", "Non-egregore", "2k", "Bespoke", "1k"]);
  expect(find(folded, "usage-pi")).toBeUndefined();
  expect(texts(find(folded, "usage-claude"))).toEqual(["62%"]);
  expect(find(folded, "usage-claude").calls.tooltip).toEqual(["Claude Code, 62% of the weekly limit used"]);
});

test("a harness in cooldown shows when it ends in place of its meter, and a model's cooldown shows only in the card", async () => {
  // Setup
  const world = workspace();
  const until = NOON + 2 * HOUR + 5 * 60 * 1000;
  const h = await sidebar(world);
  const row = (folded: boolean, cooldowns: Harness["cooldowns"]) => {
    world.usage = [{ ...claude(), cooldowns }];
    return find(h.render(folded), "usage-claude");
  };

  // Execute
  const whole = row(false, [{ model: null, until }]);
  const folded = row(true, [{ model: null, until }]);
  const late = [false, true].map(narrow => texts(row(narrow, [{ model: null, until: NOON + 50 * HOUR }])));
  const model = row(false, [{ model: "fable", until }]);

  // Assert
  expect([texts(whole), fills(whole), whole.calls.tooltip]).toEqual(
    [["Claude Code", "Until 14:05"], [], ["Claude Code, in cooldown until 14:05"]]);
  expect(texts(folded)).toEqual(["14:05"]);
  expect(late).toEqual([["Claude Code", "Until Thu 14:00"], ["Thu"]]);
  expect(texts(model)).toEqual(["Claude Code", "62%"]);
  expect(texts(h.card("claude"))).toContain("fable, in cooldown until 14:05");
});

test("the card lists every limit with its reset time, and each role and archon with its tokens", async () => {
  // Setup
  const world = workspace();
  world.usage = [
    { ...claude(), tokens: [
      { role: "spec", archon: null, output: 0 }, { role: "implementation", archon: null, output: 5_073_996 },
      { role: "archon", archon: "herald", output: 41_200 }, { role: "reviewer", archon: null, output: 2_000 },
    ] },
    harness("antigravity", { limits: [
      limit("week", 40, NOON + 50 * HOUR, "Gemini Models"), limit("five_hour", 0, null, "Gemini Models"),
      limit("week", 12, NOON + 20 * HOUR, "Claude and GPT models"),
    ] }),
  ];
  const h = await sidebar(world);

  // Execute
  const [first, second] = [h.card("claude"), h.card("antigravity")];

  // Assert
  expect(texts(first)).toEqual([
    "Claude Code", "5 hours", "23%", "Resets 14:05", "Week", "62%", "Resets Thu 14:00", "Last 7 days", "Tokens written",
    "Spec", "0", "Implementation", "5.1M", "herald", "41k", "Adversarial review", "2k",
  ]);
  expect(texts(second)).toEqual([
    "Antigravity", "Gemini Models", "Week", "40%", "Resets Thu 14:00", "5 hours", "0%", "Claude and GPT models", "Week",
    "12%", "Resets 08:00",
  ]);
  expect(fills(second)).toEqual(["40%", "0%", "12%"]);
});

test("a limit or a cooldown that ended since the daemon's last answer is gone, and a reset 6 days away has its date", async () => {
  // Setup
  const world = workspace();
  world.usage = [harness("claude", {
    limits: [limit("five_hour", 100, NOON), limit("spend", 12, NOON + 30 * 24 * HOUR), limit("week", 9, NOON + 6 * 24 * HOUR), limit("week", 8, NOON + 6 * 24 * HOUR - 1)],
    cooldowns: [{ model: null, until: NOON }],
  })];
  const h = await sidebar(world);

  // Execute
  const [row, card] = [find(h.render(), "usage-claude"), h.card("claude")];

  // Assert
  expect(texts(row)).toEqual(["Claude Code", "12%"]);
  expect(texts(card)).toEqual(["Claude Code", "Spend", "12%", "Resets Jan 28", "Week", "9%", "Resets Jan 4", "Week", "8%", "Resets Mon 11:59"]);
});

test("a reading that the daemon no longer gives is dimmed, and the row and the card say so", async () => {
  // Setup
  const world = workspace();
  world.usage = [claude()];
  const h = await sidebar(world);
  const seen = (running: boolean, error: string | null) => {
    world.read = { running, error };
    const row = find(h.render(), "usage-claude");
    return { color: row.calls.text_color, tooltip: row.calls.tooltip[0], card: texts(h.card("claude"))[1] };
  };

  // Execute
  const [current, stopped, failed] = [seen(true, null), seen(false, null), seen(true, "no answer")];

  // Assert
  const note = "Last reading: the daemon gives no new one";
  const outdated = { color: ["dim"], tooltip: `Claude Code, 62% of the weekly limit used. ${note}`, card: note };
  expect(current).toEqual({ color: undefined, tooltip: "Claude Code, 62% of the weekly limit used", card: "5 hours" });
  expect([stopped, failed]).toEqual([outdated, outdated]);
});

test("a click opens a harness's card under its row, Enter opens it at the pointer, and Escape closes it", async () => {
  // Setup
  const world = workspace();
  world.usage = [claude()];
  const h = await sidebar(world, { pane: "none" });
  const card = { mod: "sheet-side", kind: "popup", width: 294, height: 0.7, props: { menu: "usage", harness: "claude" } };

  // Execute
  const row = find(h.render(), "usage-claude");
  row.calls.on_mouse_down[1]({ bounds: { x: 0, y: 300, width: 252, height: 34 } }, h.cx);
  row.calls.on_click[0]({}, h.cx);
  await h.focus();
  h.press("down");
  const selected = h.view.selected;
  h.press("enter");
  h.card("claude").calls.on_key_down[0]({ key: "escape" }, h.cx);

  // Assert
  expect(selected).toBe("usage:claude");
  expect(h.opened).toEqual([{ ...card, at: { x: 0, y: 338 } }, card]);
  expect(h.closed).toEqual(["o1"]);
});

test("the banner's yellow band shows while the daemon polls, its red one while a page counts, and the agents stay", async () => {
  // Setup
  const world = workspace();
  let read = { running: true, polling: "polling" };
  const svg = (path: string) => { const layer = element(); layer.calls.path = [path]; return layer; };
  const banner = await load("sheet-pane", "banner.js", "banner", { div: element, svg, pages: () => world.pages, daemon: () => read });
  const bands = () => banner({}).nodes.map((layer: Element) => layer.calls.path[0].split("/").at(-1));
  const work = await load("sheet-side", "work.js", "workRows");
  const names = () => work(world.terminals, world.agents, world.panes, world.spaces).map((row: any) => row.name);
  const listed = names();

  // Execute
  const polling = bands();
  read = { running: true, polling: "paused" };
  world.pages[0].count = 0;
  const paused = bands();
  read = { running: false, polling: "polling" };
  world.terminals = world.terminals.filter(terminal => terminal.address !== "a5");
  const stopped = bands();

  // Assert
  expect(polling).toEqual(["ink.svg", "red.svg", "yellow.svg", "blue.svg", "name.svg"]);
  expect(paused).toEqual(["ink.svg", "blue.svg", "name.svg"]);
  expect(stopped).toEqual(["ink.svg", "blue.svg", "name.svg"]);
  expect(names()).toEqual(listed);
});

test("the sidebar leaves out a page that only a command shows", async () => {
  // Setup
  const world = workspace();
  world.pages.push({ mod: "item", name: "Issue", icon: "mods/item/item.svg", count: 0, listed: false });

  // Execute
  const { render } = await sidebar(world);

  // Assert
  expect(texts(render())).toContain("Inbox");
  expect(texts(render())).not.toContain("Issue");
});
