import { expect, test } from "bun:test";
import { load } from "./test-support";

async function harness() {
  const data = new Map<string, string>();
  const tasks: Promise<void>[] = [];
  const labels: string[][] = [];
  const actions: unknown[] = [];
  const after = new Map<number, ((context: unknown) => void)[]>();
  const delay = Promise.withResolvers<void>();
  const globals = {
    View: class {}, checking: () => false, props: () => null, ScrollHandle: { new: () => ({}) },
    localStorage: {
      getItem: (key: string) => data.get(key),
      setItem: (key: string, value: string) => data.set(key, value),
    },
    run: (...args: unknown[]) => actions.push(args),
    hc: async (args: string[]) => { labels.push(args); await delay.promise; return { code: 0 }; },
  };
  const cx = {
    notify() {},
    spawn(fn: (context: unknown) => Promise<void>) { tasks.push(fn(cx)); },
    timer: {
      every() {},
      after(ms: number, fn: (context: unknown) => void) { after.set(ms, [...(after.get(ms) ?? []), fn]); },
    },
  };
  const AgentList = await load("sheet-side", "agents.js", "AgentList", globals);
  const Tabs = await load("sheet-tabs", "main.js", "Tabs", globals);
  return {
    data, labels, actions, cx, release: delay.resolve,
    agents: () => new AgentList(cx, true),
    tabs() { const view = new Tabs(); view.init(null, { spawn() {} }); return view; },
    expire(ms: number) { const callbacks = after.get(ms) ?? []; after.delete(ms); for (const call of callbacks) call(cx); },
    async settled() { await Promise.all(tasks.splice(0)); },
  };
}

test("the sidebar formats shortcut chords and secondary modifiers like the key guide", async () => {
  const formatShortcut = await load("sheet-side", "menus.js", "formatShortcut");
  const chord = "secondary-shift-PageDown ctrl--";
  expect(formatShortcut(chord, false)).toBe("Ctrl ⇧ Page Down, Ctrl -");
  expect(formatShortcut(chord, true)).toBe("⇧⌘Page Down, ⌃-");
});

test("a panel left open in the last space stays closed in the space that the window starts on", async () => {
  const h = await harness();
  h.data.set("panels", '{"last":"files"}');
  const tabs = h.tabs();
  tabs.syncPanel({ id: "home" }, { hidden: false }, { active: "files" }, ["files", "changes"], h.cx);
  tabs.syncPanel({ id: "home" }, { hidden: true }, { active: "files" }, ["files", "changes"], h.cx);
  expect(h.actions).toEqual([["layout.hide", { id: "panel" }]]);
  expect(JSON.parse(h.data.get("panels")!)).toEqual({ last: "files", home: null });
});

test("the space that the window starts on opens the panel that was chosen there", async () => {
  const h = await harness();
  h.data.set("panels", '{"home":"changes"}');
  h.tabs().syncPanel({ id: "home" }, { hidden: true }, { active: "files" }, ["files", "changes"], h.cx);
  expect(h.actions).toEqual([["layout.select", { stack: "panel-body", child: "changes" }], ["layout.show", { id: "panel" }]]);
});

test("a reset that interrupts panel restoration records the final closed state", async () => {
  const h = await harness();
  h.data.set("panels", '{"s2":"files"}');
  const tabs = h.tabs();
  tabs.syncPanel({ id: "s1" }, { hidden: true }, {}, ["files"], h.cx);
  tabs.syncPanel({ id: "s2" }, { hidden: true }, {}, ["files"], h.cx);
  expect(h.actions.at(-1)).toEqual(["layout.show", { id: "panel" }]);
  tabs.syncPanel({ id: "s2" }, { hidden: true }, {}, ["files"], h.cx);
  h.expire(1000);
  tabs.syncPanel({ id: "s2" }, { hidden: true }, {}, ["files"], h.cx);
  expect(JSON.parse(h.data.get("panels")!)).toEqual({ s1: null, s2: null });
});

test("closing a panel that is unavailable in this layout preserves its saved choice", async () => {
  const h = await harness();
  h.data.set("panels", '{"s1":"files","s2":"prs"}');
  const tabs = h.tabs();
  tabs.syncPanel({ id: "s1" }, { hidden: false }, { active: "files" }, ["files"], h.cx);
  tabs.syncPanel({ id: "s2" }, { hidden: false }, { active: "files" }, ["files"], h.cx);
  expect(h.actions).toEqual([["layout.hide", { id: "panel" }]]);
  tabs.syncPanel({ id: "s2" }, { hidden: true }, {}, ["files"], h.cx);
  expect(JSON.parse(h.data.get("panels")!)).toEqual({ s1: "files", s2: "prs" });
});

test("expiring optimistic feedback cannot drop an unpin queued behind a slow pin", async () => {
  const h = await harness();
  const list = h.agents();
  const agent = { address: "cloud/t1", pinned: false };
  list.togglePin(agent, h.cx);
  list.togglePin(agent, h.cx);
  h.expire(4000);
  expect(h.labels).toEqual([["label", "cloud/t1", "herdr.pinned=1"]]);
  h.release();
  await h.settled();
  expect(h.labels).toEqual([["label", "cloud/t1", "herdr.pinned=1"], ["label", "cloud/t1", "herdr.pinned="]]);
});

test("a click after feedback expires follows the pin state shown by the row", async () => {
  const h = await harness();
  const list = h.agents();
  const agent = { address: "cloud/t1", pinned: true };
  list.togglePin(agent, h.cx);
  h.expire(4000);
  list.togglePin(agent, h.cx);
  h.release();
  await h.settled();
  expect(h.labels).toEqual([["label", "cloud/t1", "herdr.pinned="], ["label", "cloud/t1", "herdr.pinned="]]);
});
