// The sidebar of a layout with pages: search, the pages mods add, the spaces, each
// harness's use, the running agents, and settings. Folded, it shows each one's icon alone.
import { div, svg } from "gpui-kit";
import { h_flex, v_flex, ScrollHandle } from "gpui-base";
import { archons, pages } from "egregore";
import { agents, checking, focused, layout, nextCommand, panes, run, setAgentOrder, setShared, shared, spaces, terminals, window } from "herdr";
import { icon, iconButton, openMachines, paletteHint, stopPress } from "./menus.js";
import { current, shownName, spaceMark, SpaceList } from "./spaces.js";
import { findNode, toggleSidebar } from "./sidebar.js";
import { UsageRows } from "./usage.js";
import { AEON, wakingArchons, workRows } from "./work.js";

// The window buttons sit over the sidebar's top where the layout draws the title bar.
const underLights = () => window()?.platform === "macos" && window()?.titlebar === "none" && !window()?.fullscreen;
const button = (t, id, glyph, label, action) => iconButton(t, id, label, action).size(28).child(icon(glyph, 18));
// The keyboard's place, drawn over a row so that it moves nothing.
const ring = t => div().absolute().top(0).left(0).size_full().border(2).border_color(t.ring);
const row = (id, folded) => h_flex().id(id).relative().min_h(34).flex_none().items_center().gap(10).cursor_pointer()
  .px(folded ? 0 : 14).py(folded ? 8 : 6).when(folded, el => el.justify_center());
// A row is filled where it is current, and shades under the pointer elsewhere.
const filled = (el, t, fill) => fill ? el.bg(fill) : el.hover(s => s.bg(t.hover));

function agentMark(t, mark) {
  if (mark === AEON) return svg("mods/sheet-side/triangle.svg").size(10).flex_none().text_color(t.yellow);
  if (mark === "blocked") return div().size(10).flex_none().bg(t.red);
  return div().size(10).flex_none().rounded_full().bg(t.working);
}

// An agent no pane shows gets a tab.
function openAgent(address) {
  if (panes().some(pane => pane.terminal === address)) run("pane.focus", { terminal: address });
  else run("terminal.keep", { terminal: address, place: "tab" });
}

// Shows an archon on the Archons page, which follows each new `at` once.
function openArchon(name) {
  setShared("archons.open", { name, at: (shared("archons.open")?.at ?? 0) + 1 });
  run("page.open", { name: "Archons" });
}

// The spaces drawn as this sidebar's rows. `drawn` maps each row to its space,
// for the keyboard; `quiet` is the active space while a page or an agent is current.
class PageSpaceList extends SpaceList {
  keyed(t, element, space) {
    this.drawn.set(element, space);
    return element.when(this.ringOn === space.id, el => el.child(ring(t)));
  }

  fillOf(t, space) {
    return space.active && (this.quiet ? t.selected : t.solid);
  }

  row(r, t, fill, fromIndex, sp) {
    const { w, g, tree } = r;
    const rt = w.active && !this.quiet ? current(t) : t;
    const el = filled(row(`space-${w.id}`, false).tooltip(w.name).text_color(rt.foreground), t, this.fillOf(t, w));
    this.draggable(el, r, rt.accent, fromIndex, sp)
      .when(tree, el => el.pl(36).child(svg("mods/workspace-chrome/branch.svg").size(13).flex_none().text_color(rt.dim)))
      .when(!tree, el => el.child(spaceMark(w.name, fill, 10)))
      .child(div().flex_initial().min_w(48).truncate().child(tree ? w.name : shownName(w.name)))
      .child(g ? this.gitTail(g, tree, w.name, rt) : div().flex_1());
    return this.keyed(t, el, w);
  }

  compact({ w }, t, fill) {
    const el = filled(row(`space-${w.id}`, true).tooltip(w.name), t, this.fillOf(t, w))
      .text_color(w.active && !this.quiet ? t.solid_foreground : t.foreground)
      .on_click(() => run("space.select", { id: w.id }))
      .on_mouse_down("right", () => this.menu(w))
      .child(spaceMark(w.name, fill, 10));
    return this.keyed(t, el, w);
  }
}

export class PagesSidebar {
  constructor(part, cx, persist) {
    this.part = part;
    if (part !== "lists") return;
    this.spaces = new PageSpaceList(cx, persist);
    this.usage = new UsageRows();
    this.scroll = ScrollHandle.new();
    this.handle = cx.focus_handle();
    this.items = [];
    this.selected = null;
    if (!checking()) this.listen(cx);
  }

  // `pane.go` gives this list the keyboard; the current row is where it starts.
  listen(cx) {
    cx.spawn(async cx => {
      for (;;) {
        if (await nextCommand() !== "focus") continue;
        this.handle.focus();
        this.select(this.items.find(item => item.key === this.current) ?? this.items[0]);
        cx.notify();
      }
    });
  }

  select(item) {
    if (!item) return;
    this.selected = item.key;
    this.scroll.scroll_to_item(item.index);
  }

  onKey(e, cx) {
    const count = this.items.length;
    const at = this.items.findIndex(item => item.key === this.selected);
    const leave = () => run("pane.go", { direction: "right" });
    const move = {
      down: () => this.select(this.items[(at + 1) % count]),
      up: () => this.select(this.items[(Math.max(at, 0) + count - 1) % count]),
      home: () => this.select(this.items[0]),
      end: () => this.select(this.items[count - 1]),
      enter: () => this.items[at]?.act(),
      space: () => this.items[at]?.act(),
      right: leave,
      escape: leave,
      l: e.modifiers?.alt ? leave : null,
    }[e.key];
    if (!move) return;
    move();
    cx.stop_propagation();
    cx.notify();
  }

  search(t, folded) {
    const mac = window()?.platform === "macos";
    const hint = paletteHint(mac);
    return h_flex().id("sidebar-search").h(34).min_w(0).items_center().gap(10).cursor_pointer().tooltip("Search or run")
      .text_color(t.dim).bg(t.background).hover(s => s.bg(t.hover))
      .when(folded, el => el.w_full().flex_none().justify_center())
      .when(!folded, el => el.flex_1().pl(6).pr(10))
      .on_mouse_down("left", stopPress).on_click(() => run("app.palette"))
      .child(svg("mods/sheet-side/mark.svg").size(26).flex_none().text_color(t.foreground))
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child("Search"))
        .when(Boolean(hint), el => el.child(div().flex_none().text_size(13).child(hint))));
  }

  // The top block is taller while folded: the mark sits over the fold button.
  fit(height) {
    const node = findNode(layout(), "sidebar-top");
    if (!node || node.size?.px === height) { this.fitted = null; return; }
    if (this.fitted === height) return;
    this.fitted = height;
    run("layout.resize", { id: "sidebar-top", px: height });
  }

  top(t, folded) {
    const lights = underLights();
    this.fit(folded ? (lights ? 116 : 90) : 52);
    const fold = button(t, "sidebar-fold", "sidebar", folded ? "Unfold the sidebar" : "Fold the sidebar", toggleSidebar);
    if (folded) return v_flex().size_full().pt(lights ? 36 : 10).pb(8).gap(4).items_center().text_color(t.foreground)
      .child(this.search(t, true)).child(fold.w_full().h(34));
    return h_flex().size_full().pt(10).pb(8).pl(10).pr(8).gap(4).items_center().text_size(15).text_color(t.foreground)
      .when(lights, el => el.justify_end())
      .when(!lights, el => el.child(this.search(t, false)))
      .child(fold);
  }

  foot(t, folded) {
    const machine = spaces().find(s => s.active)?.machine ?? null;
    const buttons = [
      button(t, "sidebar-settings", "settings", "Settings", () => run("app.settings")),
      button(t, "sidebar-machines", machine ? "server" : "monitor", machine ?? "This computer", openMachines),
    ];
    return h_flex().size_full().pt(6).items_start().border_t(1).border_color(t.border).text_color(t.foreground)
      .when(folded, el => el.justify_center())
      .when(!folded, el => el.px(9).gap(2))
      .children(folded ? buttons.map(button => button.w(24)) : buttons);
  }

  // Adds a row the keyboard stops at.
  addStop(children, key, element, act) {
    this.items.push({ key, index: children.length, act });
    children.push(element);
  }

  ringed(element, t, key) {
    return element.when(this.selected === key && this.handle.is_focused(), el => el.child(ring(t)));
  }

  // What the window shows: the focused pane's page, else its agent, else the space.
  currentKey(work, listed) {
    const focus = focused();
    const mod = listed.panes.find(pane => pane.pane === focus?.pane)?.mod;
    if (listed.pages.some(page => page.mod === mod)) return `page:${mod}`;
    const address = focus?.shown ?? focus?.terminal;
    if (work.some(agent => agent.address === address)) return `agent:${address}`;
    return `space:${listed.spaces.find(s => s.active)?.id}`;
  }

  addPage(children, t, page, folded) {
    const key = `page:${page.mod}`;
    const on = this.current === key;
    const act = () => run("page.open", { name: page.name, mod: page.mod });
    const count = page.count > 0 ? h_flex().flex_none().items_center().bg(t.red).text_color(t.red_foreground)
      .text_size(13).font_semibold().px(folded ? 4 : 7).h(folded ? 16 : 20)
      .when(folded, el => el.absolute().top(0).right(3))
      .child(String(page.count)) : null;
    const element = filled(row(`page-${page.mod}`, folded).tooltip(page.name), t, on && t.solid)
      .when(on, el => el.text_color(t.solid_foreground))
      .on_click(act)
      .child(svg(page.icon).size(18).flex_none())
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(page.name)))
      .when(Boolean(count), el => el.child(count));
    this.addStop(children, key, this.ringed(element, t, key), act);
  }

  addAgent(children, t, agent, folded) {
    const key = `agent:${agent.address}`;
    const on = this.current === key;
    const act = () => openAgent(agent.address);
    const element = filled(row(`agent-${agent.address}`, folded).tooltip(folded ? agent.name : agent.title || agent.name), t, on && t.solid)
      .when(on, el => el.text_color(t.solid_foreground))
      .on_click(act)
      .child(agentMark(t, agent.mark))
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(agent.name)));
    this.addStop(children, key, this.ringed(element, t, key), act);
  }

  addArchon(children, t, { name, title }, folded) {
    const key = `archon:${title}`;
    const act = () => openArchon(title);
    const element = filled(row(`archon-row-${title}`, folded).tooltip(title), t, null).on_click(act).child(agentMark(t, AEON))
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(name)));
    this.addStop(children, key, this.ringed(element, t, key), act);
  }

  heading(t, title) {
    return h_flex().flex_none().pt(16).pr(8).pb(4).pl(14).items_center().text_size(14).font_medium().text_color(t.dim)
      .child(div().flex_1().child(title));
  }

  // The running agents, in the order the agent commands count them.
  work(listed) {
    const rows = workRows(terminals(), agents(), listed.panes, listed.spaces);
    setAgentOrder(rows.map(agent => agent.address));
    return rows;
  }

  spaceRows(children, t, folded, listed) {
    this.spaces.quiet = !this.current.startsWith("space:");
    this.spaces.ringOn = this.handle.is_focused() && this.selected?.startsWith("space:") ? this.selected.slice(6) : null;
    this.spaces.drawn = new Map();
    for (const element of this.spaces.rows(t, folded, listed.spaces)) {
      const space = this.spaces.drawn.get(element);
      if (space) this.addStop(children, `space:${space.id}`, element, () => run("space.select", { id: space.id }));
      else children.push(element);
    }
  }

  usageRows(children, t, folded) {
    const rows = this.usage.list(t, folded, id => filled(row(id, folded), t));
    if (!folded && rows.length) children.push(this.heading(t, "Usage"));
    for (const { key, element, act } of rows) this.addStop(children, key, this.ringed(element, t, key), act);
  }

  children(t, folded) {
    // Each read copies its whole list, so one render takes one of each.
    const listed = { pages: pages().filter(page => page.listed), panes: panes(), spaces: spaces() };
    const work = this.work(listed);
    this.current = this.currentKey(work, listed);
    this.items = [];
    const children = [];
    if (!folded && underLights()) children.push(h_flex().flex_none().px(10).pb(8).child(this.search(t, false)));
    for (const page of listed.pages) this.addPage(children, t, page, folded);
    if (!folded) {
      const add = () => run("space.new");
      const plus = button(t, "sidebar-add-space", "plus", "Add a space", add).relative();
      this.addStop(children, "add-space", this.heading(t, "Spaces").child(this.ringed(plus, t, "add-space")), add);
    }
    this.spaceRows(children, t, folded, listed);
    this.usageRows(children, t, folded);
    const waking = wakingArchons(archons(), terminals());
    if (!folded && work.length + waking.length) children.push(this.heading(t, "Agents"));
    // An archon that wakes follows the aeon, which `workRows` puts first.
    const aeons = work.filter(agent => agent.name === AEON);
    for (const agent of aeons) this.addAgent(children, t, agent, folded);
    for (const archon of waking) this.addArchon(children, t, archon, folded);
    for (const agent of work.slice(aeons.length)) this.addAgent(children, t, agent, folded);
    return children;
  }

  // Scrolls to what became current, such as a space chosen with a key.
  reveal() {
    if (this.current === this.revealed) return;
    this.revealed = this.current;
    const item = this.items.find(item => item.key === this.current);
    if (item) this.scroll.scroll_to_item(item.index);
  }

  lists(t, folded) {
    const children = this.children(t, folded);
    this.reveal();
    return v_flex().size_full().min_h(0).text_size(15).line_height(1.4).text_color(t.foreground).track_focus(this.handle)
      .on_key_down((e, cx) => this.onKey(e, cx))
      .on_window_mouse_move((e, cx) => {
        if (e.pressed_button !== "left") this.spaces.cancelDrag(cx);
      })
      .child(v_flex().id("sidebar-scroll").flex_1().min_h(0).overflow_y_scrollbar().mode("hover").track_scroll(this.scroll)
        .children(children));
  }

  render(t, folded) {
    if (this.part === "top") return this.top(t, folded);
    if (this.part === "foot") return this.foot(t, folded);
    return this.lists(t, folded);
  }
}
