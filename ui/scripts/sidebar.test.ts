import { expect, test } from "bun:test";
import { load } from "./test-support";

// The sidebar of a layout with pages, without a window or a core.
class Element {
  nodes: any[] = [];
  calls: Record<string, any[]> = {};
  constructor() {
    const proxy: Element = new Proxy(this, {
      get: (target, key: string) => key in target ? (target as any)[key] : (...args: any[]) => {
        if (key === "child") target.nodes.push(args[0]);
        else if (key === "children") target.nodes.push(...args[0]);
        else if (key === "when") { if (args[0]) args[1](proxy); }
        else target.calls[key] = args;
        return proxy;
      },
    });
    return proxy;
  }
}
const element = () => new Element();
const find = (root: any, id: string): any => {
  if (root?.calls?.id?.[0] === id) return root;
  for (const child of root?.nodes ?? []) {
    const found = find(child, id);
    if (found) return found;
  }
};
const texts = (node: any): string[] => typeof node === "string" ? [node] : (node?.nodes ?? []).flatMap(texts);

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
    "({ SIDEBAR, FOLD_UNDER, defaultWidth, expanded, findNode, foldSidebar, pagesLook, sidebarChoiceKey, toggleSidebar, unfoldSidebar, windowFoldKey })", bindings);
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

const workspace = () => ({
  pages: [{ mod: "inbox", name: "Inbox", icon: "mods/inbox/inbox.svg", count: 11 }, { mod: "archons", name: "Archons", icon: "mods/archons/archons.svg", count: 0 }],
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
  const scrolled: number[] = [];
  let order: string[] = [];
  let command: (value: string) => void = () => {};
  const work = await load("sheet-side", "work.js", "workRows");
  class SpaceList {
    pressed = null;
    rows(t: unknown, folded: boolean, spaces: any[]) {
      return spaces.map(w => folded ? (this as any).compact({ w }, t, "#000") : (this as any).row({ w, i: 0, g: null }, t, "#000", -1, spaces));
    }
    draggable(el: unknown) { return el; }
  }
  const bindings = {
    div: element, svg: element, h_flex: element, v_flex: element, ScrollHandle: { new: () => ({ scroll_to_item: (index: number) => scrolled.push(index) }) },
    SpaceList, current: (t: unknown) => t, shownName: (name: string) => name, spaceMark: element, icon: element, formatShortcut: () => "", workRows: work,
    pages: () => world.pages, spaces: () => world.spaces, panes: () => world.panes, agents: () => world.agents, terminals: () => world.terminals,
    focused: () => focus, keys: () => [], layout: () => null, window: () => ({ platform: "linux" }), checking: () => false,
    nextCommand: () => new Promise<string>(resolve => { command = resolve; }),
    run: (...args: unknown[]) => ran.push(args), setAgentOrder: (addresses: string[]) => { order = addresses; },
    openOverlay() {}, toggleSidebar() {}, findNode: () => null,
  };
  const { PagesSidebar, openAgent } = await load("sheet-side", "pages.js", "({ PagesSidebar, openAgent })", bindings);
  const handle = { focused: false, focus() { this.focused = true; }, is_focused() { return this.focused; } };
  const cx = { focus_handle: () => handle, notify() {}, stop_propagation() {}, spawn: (fn: (context: unknown) => Promise<void>) => { fn(cx); } };
  const view = new PagesSidebar("lists", cx, false);
  const theme = new Proxy({}, { get: (_, name) => name });
  const render = (folded = false) => view.render(theme, folded) as Element;
  return {
    view, render, ran, scrolled, handle, openAgent,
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

test("the banner's yellow band goes with the daemon and its red one with the last count, and the agents stay", async () => {
  const world = workspace();
  const svg = (path: string) => { const layer = element(); layer.calls.path = [path]; return layer; };
  const banner = await load("sheet-pane", "banner.js", "banner", { div: element, svg, pages: () => world.pages, terminals: () => world.terminals });
  const bands = () => banner({}).nodes.map((layer: Element) => layer.calls.path[0].split("/").at(-1));
  const work = await load("sheet-side", "work.js", "workRows");
  const names = () => work(world.terminals, world.agents, world.panes, world.spaces).map((row: any) => row.name);
  const listed = names();
  expect(bands()).toEqual(["ink.svg", "red.svg", "yellow.svg", "blue.svg", "name.svg"]);

  world.terminals = world.terminals.filter(terminal => terminal.address !== "a5");
  world.pages[0].count = 0;

  expect(bands()).toEqual(["ink.svg", "blue.svg", "name.svg"]);
  expect(names()).toEqual(listed);
});
