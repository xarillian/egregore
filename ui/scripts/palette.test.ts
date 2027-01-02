import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { Element, element, find, load, texts } from "./test-support";

// Exercise the shipped palette's handler with the pixel deltas from GPUI.
const source = await readFile(new URL("../defaults/frame/palette/main.js", import.meta.url), "utf8");
let platform = "linux";
const icons: string[] = [];
let dark = true;
const home = "/home/app";
let disk: Record<string, string> = {};
const shipped = [["graphite", false], ["ink", false], ["moss", false], ["paper", true], ["atom-one-dark", false], ["mine-light", true], ["win98", true]];
// The pages, spaces and agents the window shows.
let world = { pages: [] as any[], issues: [] as any[], spaces: [] as any[], panes: [] as any[], agents: [] as any[], terminals: [] as any[] };
const ran: unknown[][] = [];
let tree: unknown = null;
const values = {
  pages: () => world.pages, work: () => ({ issues: world.issues }), spaces: () => world.spaces, panes: () => world.panes, agents: () => world.agents,
  terminals: () => world.terminals, layout: () => tree, run: (...args: unknown[]) => ran.push(args), props: () => ({}), closeOverlay() {},
  localStorage: { getItem: () => null, setItem() {} },
  View: class {}, div: element, svg: (path: string) => { icons.push(path); return element(); }, v_flex: element, h_flex: element, Input: { new: element }, theme: () => ({}), keys: () => [], win: () => ({ platform }),
  commands: () => [
    { name: "app.theme", args: [{ name: "name", required: true }], about: "Use a theme." },
    { name: "mod.open", args: [{ name: "name", required: true }], about: "Open a mod." },
    { name: "mod.clone", args: [{ name: "name", required: true }], about: "Copy a mod." },
    { name: "tab.rename", args: [{ name: "id", required: false }, { name: "name", required: true }], about: "Rename a tab." },
    { name: "layout.resize", args: [{ name: "id", required: true }, { name: "px", required: false }], about: "Resize." },
    { name: "tab.new", args: [{ name: "name", required: false }], about: "New tab." },
  ], layouts: () => ["main", "win98"], shared: () => "main",
  themes: () => shipped.map(([name, light]) => ({ name, light })), settings: () => ({ dark }),
  appHome: () => home,
  readdir: async (path: string) => {
    if (path !== `${home}/mods`) throw new Error("no such folder");
    return [...new Set(Object.keys(disk).map((k) => k.split("/")[4]))];
  },
  exists: (path: string) => {
    if (path === `${home}/mods/blocked/main.js`) throw new Error("permission denied");
    return Promise.resolve(path in disk);
  },
  readFile: async (path: string) => {
    if (!(path in disk)) throw new Error("no such file");
    return disk[path];
  },
};
const body = source
  .replace(/^import .*;\n/gm, "")
  .replace("export default class Palette", "class Palette")
  .replace("export async function modPalettes", "async function modPalettes");
const { Palette, modPalettes, keyOf, formatShortcut } = new Function(...Object.keys(values), `${body}\nreturn { Palette, modPalettes, keyOf, formatShortcut };`)(...Object.values(values));

test("shortcut labels follow the key grammar on both platforms", () => {
  for (const [keys, linux, mac] of [
    ["ctrl-shift-t", "Ctrl ⇧ T", "⌃⇧T"],
    ["sHiFt-cTrL->", "Ctrl ⇧ >", "⌃⇧>"],
    ["ctrl->", "Ctrl >", "⌃>"],
    ["ctrl-a->ä", "Ctrl A", "⌃A"],
    ["ctrl--", "Ctrl -", "⌃-"],
    ["-", "-", "-"],
    ["f2", "F2", "F2"],
    ["ctrl-shift", "Ctrl ⇧", "⌃⇧"],
    ["shift-ctrl", "Ctrl ⇧", "⌃⇧"],
    ["cmd-alt-shift-ctrl-fn", "Ctrl Alt Super Fn ⇧", "⌃⌥⌘Fn⇧"],
    ["secondary-T f2 ctrl--", "Ctrl ⇧ T, F2, Ctrl -", "⇧⌘T, F2, ⌃-"],
    ["ctrl-a", "Ctrl A", "⌃A"],
    ["ctrl a", "Ctrl, A", "⌃, A"],
    ["shift-a", "⇧ A", "⇧A"],
    ["shift a", "⇧, A", "⇧, A"],
    ["shift-pageup win-]", "⇧ Page Up, Super ]", "⇧Page Up, ⌘]"],
    ["   ", "", ""],
  ]) {
    expect(formatShortcut(keys, false)).toBe(linux);
    expect(formatShortcut(keys, true)).toBe(mac);
  }
});

test("palette follows small pixel movements and converted wheel deltas", () => {
  for (const delta of [-1, -3.9, -4, -48]) {
    const view = new Palette();
    view.query = "command"; view.at = 0; view.scroll = 0; view.input = {}; view.handle = {};
    view.rows = () => Array.from({ length: 50 }, (_, i) => ({ e: { name: "test", title: `Command ${i}`, args: {} } }));
    const list = find(view.render(), "palette-rows");
    expect(list).toBeDefined();
    list!.calls.on_scroll_wheel[0]({ delta: { y: delta } }, { notify() {} });
    expect(view.scroll).toBe(-delta);
  }
});

const sidebarRows = await load("sheet-side", "work.js", "workRows");
const paletteRows = new Function(...Object.keys(values), `${body}\nreturn workRows;`)(...Object.values(values));
const running = {
  pages: [{ mod: "inbox", name: "Inbox", listed: true }, { mod: "item", name: "Issue", listed: false }],
  issues: [
    { id: "acme/app#547", issue: "#547", title: "Update both programs" },
    { id: "acme/app#548", issue: "#548", title: null },
  ],
  spaces: [{ id: "s1", name: "chorus-rust", tabs: [{ id: "t1", name: "1" }, { id: "t2", name: "fix login", named: true }] }],
  panes: [{ pane: "p1", tab: "t2", terminal: "a2", program: { name: "Claude Code", agent: true } }],
  agents: [{ address: "a2", tab: "t2", status: "working", program: { name: "Claude Code" } }],
  terminals: [
    { address: "a1", state: "live", labels: { "egregore.stage": "implement", "egregore.issue": "#528", "egregore.title": "#528: Merge guarded files" } },
    { address: "a2", state: "live", labels: {} },
    { address: "a3", state: "live", parent: "a1", labels: { "egregore.stage": "spec", "egregore.issue": "ENG-12" } },
    { address: "a4", state: "live", labels: { "egregore.role": "aeon" } },
    { address: "a5", state: "live", labels: { "egregore.role": "daemon" } },
    { address: "a6", state: "live", labels: { "egregore.archon": "acme__app___2e-js__docs" } },
  ],
};

test("search names each running agent as the sidebar does", () => {
  const args = [running.terminals, running.agents, running.panes, running.spaces] as const;
  expect(paletteRows(...args)).toEqual(sidebarRows(...args));
  expect(sidebarRows(...args).map((r: any) => r.name)).toEqual(["aeon", "docs", "impl-528", "fix login"]);
});

test("search finds a page, an issue by its number or its title, a space, and an agent by its work or its title, and Enter runs it", () => {
  world = running;
  for (const [query, command, args] of [
    ["inbox", "page.open", { name: "Inbox", mod: "inbox" }],
    ["547", "page.open", { name: "Issue", title: "#547", props: { item: "acme/app#547" } }],
    ["both programs", "page.open", { name: "Issue", title: "#547", props: { item: "acme/app#547" } }],
    ["548", "page.open", { name: "Issue", title: "#548", props: { item: "acme/app#548" } }],
    ["chorus", "space.select", { id: "s1" }],
    ["impl-528", "terminal.keep", { terminal: "a1", place: "tab" }],
    ["merge guarded", "terminal.keep", { terminal: "a1", place: "tab" }],
    ["fix login", "pane.focus", { terminal: "a2" }],
    ["new tab", "tab.new", {}],
  ] as const) {
    const view = new Palette();
    view.query = query; view.recent = [];
    ran.length = 0;
    view.go(view.rows()[0]?.e);
    expect(ran, query).toEqual([[command, args]]);
  }
  world = { pages: [], issues: [], spaces: [], panes: [], agents: [], terminals: [] };
});

test("search leaves out the issues when no page shows them", () => {
  // Setup
  world = { ...running, pages: [] };
  const view = new Palette();
  view.query = "547"; view.recent = [];

  // Execute
  const groups = view.rows().map((row: any) => row.e?.group);

  // Assert
  expect(groups).not.toContain("Issue");
  world = { pages: [], issues: [], spaces: [], panes: [], agents: [], terminals: [] };
});

test("search leaves out a page that only a command shows", () => {
  // Setup
  world = running;
  const view = new Palette();
  view.query = ""; view.recent = [];

  // Execute
  const pages = view.rows().flatMap((row: any) => (row.e?.group === "Page" ? [row.e.title] : []));

  // Assert
  expect(pages).toEqual(["Inbox"]);
  world = { pages: [], issues: [], spaces: [], panes: [], agents: [], terminals: [] };
});

test("search offers to fold the sidebar only in a layout with the tab row that folds it", () => {
  // Setup
  const view = new Palette();
  view.query = "fold"; view.recent = [];
  const offered = () => view.rows().some((r: any) => r.e.name === "sheet-tabs.fold");

  // Execute
  const without = offered();
  tree = { children: [{ children: [{ content: { mod: "sheet-tabs" } }] }] };
  const within = offered();
  tree = null;

  // Assert
  expect([without, within]).toEqual([false, true]);
});

test("search offers to stop, start, and pause the daemon only in a layout with the buttons that do it", () => {
  // Setup
  const view = new Palette();
  view.query = "daemon"; view.recent = [];
  const offered = () => view.rows().map((r: any) => r.e.name).filter((name: string) => name.startsWith("daemon-buttons."));

  // Execute
  const without = offered();
  tree = { children: [{ children: [{ content: { mod: "daemon-buttons" } }] }] };
  const within = offered().sort();
  tree = null;

  // Assert
  expect(without).toEqual([]);
  expect(within).toEqual(["daemon-buttons.pause", "daemon-buttons.play", "daemon-buttons.stop"]);
});

test("search wraps its arrows at both ends and says when nothing matches", () => {
  const view = new Palette();
  view.query = ""; view.at = 0; view.scroll = 0; view.input = {}; view.handle = {};
  view.rows = () => Array.from({ length: 3 }, (_, i) => ({ e: { name: "test", title: `Command ${i}`, args: {} } }));
  const press = (key: string) => view.render().calls.on_key_down[0]({ key }, { notify() {}, stop_propagation() {} });
  press("up");
  expect(view.at).toBe(2);
  press("down");
  expect(view.at).toBe(0);
  view.rows = () => [];
  view.query = "zebra";
  expect(texts(view.render())).toContain("No match.");
});

test("palette scrolls past group titles with small movements", () => {
  for (const delta of [-3, -16, -25]) {
    const view = new Palette();
    view.query = ""; view.at = 0; view.scroll = 0; view.input = {}; view.handle = {};
    view.rows = () => Array.from({ length: 30 }, (_, i) => ({ head: `Group ${Math.floor(i / 6)}`, e: { name: "test", title: `Command ${i}`, args: {} } }));
    for (let step = 0; step < 400 && (step === 0 || view.scroll < view.maxScroll); step++) {
      const list = find(view.render(), "palette-rows");
      const before = view.scroll;
      list!.calls.on_scroll_wheel[0]({ delta: { y: delta } }, { notify() {} });
      view.render();
      expect(view.scroll).toBe(Math.min(before - delta, view.maxScroll));
    }
    expect(view.scroll).toBe(view.maxScroll);
  }
});

test("palette offers only the themes that can show in the current appearance", () => {
  const offered = () => {
    const view = new Palette();
    view.query = ""; view.recent = [];
    return view.rows().map((r: any) => r.e).filter((e: any) => e.name === "app.theme").map((e: any) => e.args.name);
  };
  dark = true;
  expect(offered()).toEqual(["graphite", "ink", "moss", "atom-one-dark"]);
  dark = false;
  // win98 is the Herdr 98 layout's own theme, so it isn't offered here.
  expect(offered()).toEqual(["paper", "mine-light"]);
});

// Entries from the mods' mod.json files, as the palette lists them.
async function listed(spec: Record<string, unknown>, query = "") {
  disk = {};
  for (const [name, manifest] of Object.entries(spec)) {
    disk[`${home}/mods/${name}/mod.json`] = typeof manifest === "string" ? manifest : JSON.stringify(manifest);
    disk[`${home}/mods/${name}/main.js`] = "";
  }
  const view = new Palette();
  view.query = query; view.recent = [];
  const before = new Set(view.rows().map((r: any) => r.e.id));
  view.mods = await modPalettes(home);
  return view.rows().map((r: any) => r.e).filter((e: any) => !before.has(e.id));
}
const tui = { title: "TUI sessions", command: "mod.open", args: { name: "tui-sessions" }, words: "tui agents" };

test("a mod's palette entry is listed under Mod and found by its words", async () => {
  const spec = { "tui-sessions": { place: "none", palette: [tui] } };
  const [e, ...rest] = await listed(spec);
  expect(rest).toEqual([]);
  expect(e).toMatchObject({ name: "mod.open", args: { name: "tui-sessions" }, group: "Mod", title: "TUI sessions" });
  expect(e.words).toContain("tui agents");
  expect((await listed(spec, "agents")).map((x: any) => x.title)).toEqual(["TUI sessions"]);
});

test("a mod's palette entry defaults args and words, and may pick a group", async () => {
  const found = await listed({
    a: { palette: [{ title: "New tab here", command: "tab.new", args: { name: "work" }, group: "Tab" }] },
    b: { palette: [{ title: "Other", command: "b.toggle" }] },
    c: { palette: [{ title: "Scaled", command: "layout.resize", args: { id: "sidebar" } }] },
  });
  expect(found.find((e: any) => e.title === "New tab here")).toMatchObject({ args: { name: "work" }, group: "Tab" });
  expect(found.find((e: any) => e.title === "Other")).toMatchObject({ name: "b.toggle", group: "Mod" });
  expect(found.find((e: any) => e.title === "Scaled")).toMatchObject({ args: { id: "sidebar" } });
});

test("entries that can't run are skipped", async () => {
  const found = await listed({
    ok: { palette: [{ title: "Fine", command: "mod.open", args: { name: "ok" } }] },
    bad: {
      palette: [
        { command: "tab.new" },
        { title: "  ", command: "tab.new" },
        { title: "No command" },
        { title: "Unknown command", command: "nothing.here" },
        { title: "Unknown arg", command: "tab.new", args: { nope: 1 } },
        { title: "Missing arg", command: "mod.open" },
        { title: "Missing id", command: "layout.resize" },
        { title: "Args not an object", command: "tab.new", args: ["x"] },
        { title: "Missing mod folder", command: "mod.open", args: { name: "gone" } },
        { title: "Null required arg", command: "layout.resize", args: { id: null } },
        { title: "Blank required arg", command: "layout.resize", args: { id: "  " } },
        { title: "Non-string target", command: "layout.resize", args: { id: 42 } },
        { title: "An empty mod command", command: "bad." },
        { title: "Another mod's action", command: "ok.toggle", mod: "ok" },
        { title: "Mod command with args", command: "bad.toggle", args: { a: 1 } },
        { title: "Mod not installed", command: "gone.toggle" },
        "not an entry",
        null,
      ],
    },
    broken: "{ not json",
    plain: { place: "right" },
  });
  expect(found.map((e: any) => e.title)).toEqual(["Fine"]);
});

test("a rename entry may leave the name for the window to ask", async () => {
  const found = await listed({ a: { palette: [{ title: "Rename this tab", command: "tab.rename", args: { id: "t1" } }] } });
  expect(found.map((e: any) => e.title)).toEqual(["Rename this tab"]);
});

test("a mod's entry that repeats a listed one isn't listed twice", async () => {
  const found = await listed({ a: { palette: [
    { title: "Mine", command: "tab.new" },
    { title: "Next to Mine", command: "tab.new" },
    { title: "Go", command: "mod.open", args: { name: "picker" } },
  ] } });
  expect(found).toEqual([]);
});

test("palette loader skips hidden folders and survives a folder it can't read", async () => {
  disk = {
    [`${home}/mods/.git/mod.json`]: JSON.stringify({ palette: [{ title: "Hidden", command: "tab.new" }] }),
    [`${home}/mods/a/mod.json`]: JSON.stringify({ palette: [{ title: "Shown", command: "tab.new" }] }),
  };
  const linkOnly = { palette: [
    { ...tui, args: { name: "a" } },
    { ...tui, args: { name: "blocked" } },
    { title: "Still listed", command: "tab.new" },
  ] };
  disk[`${home}/mods/b/mod.json`] = JSON.stringify(linkOnly);
  disk[`${home}/mods/blocked/main.js`] = "";
  expect((await modPalettes(home)).map((e: any) => e.title)).toEqual(["Shown", "Still listed"]);
  expect(await modPalettes("/elsewhere")).toEqual([]);
});

test("the palette deduplicates equivalent arguments and shows the binding for the whole action", async () => {
  const [first, ...rest] = await listed({
    a: { palette: [
      { title: "Show left", command: "layout.resize", args: { id: "left", px: 250 }, group: "Recent" },
      { title: "Same action", command: "layout.resize", args: { px: 250, id: "left" } },
    ] },
  });
  expect(rest).toEqual([]);
  expect(first).toMatchObject({ title: "Show left", group: "Mod" });
  expect(keyOf(first, [
    { section: "global", keys: "f6", action: "layout.resize:left" },
    { section: "global", keys: "f7", action: '{"args":{"px":250,"id":"left"},"command":"layout.resize"}' },
  ])).toBe("f7");
});
