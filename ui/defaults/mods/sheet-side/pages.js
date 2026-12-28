// The sidebar of a layout with pages: search, the pages mods add, the spaces,
// the running agents, and settings. Folded, it shows each one's icon alone.
import { div, svg } from "gpui-kit";
import { h_flex, v_flex, ScrollHandle } from "gpui-base";
import { agents, checking, focused, keys, layout, nextCommand, openOverlay, pages, panes, run, setAgentOrder, spaces, terminals, window } from "herdr";
import { formatShortcut, icon } from "./menus.js";
import { current, shownName, spaceMark, SpaceList } from "./spaces.js";
import { findNode, toggleSidebar } from "./sidebar.js";
import { workRows } from "./work.js";

// The window buttons sit over the sidebar's top where the layout draws the title bar.
const underLights = () => window()?.platform === "macos" && window()?.titlebar === "none" && !window()?.fullscreen;
const stop = (_e, cx) => cx.stop_propagation();
const iconButton = (t, id, glyph, label, action) => h_flex().id(id).size(28).flex_none().items_center().justify_center()
  .hover(s => s.bg(t.hover).text_color(t.foreground)).cursor_pointer().tooltip(label)
  .on_mouse_down("left", stop).on_click(action).child(icon(glyph, 18));
// The keyboard's place, drawn over a row so that it moves nothing.
const ring = t => div().absolute().top(0).left(0).size_full().border(2).border_color(t.ring);
const row = (id, folded) => h_flex().id(id).relative().min_h(34).flex_none().items_center().gap(10).cursor_pointer()
  .px(folded ? 0 : 14).py(folded ? 8 : 6).when(folded, el => el.justify_center());

function agentMark(t, mark) {
  if (mark === "aeon") return svg("mods/sheet-side/triangle.svg").size(10).flex_none().text_color(t.yellow);
  if (mark === "blocked") return div().size(10).flex_none().bg(t.red);
  return div().size(10).flex_none().rounded_full().bg(t.working);
}

// An agent no pane shows gets a tab.
export function openAgent(address) {
  if (panes().some(pane => pane.terminal === address)) run("pane.focus", { terminal: address });
  else run("terminal.keep", { terminal: address, place: "tab" });
}

// The spaces drawn as this sidebar's rows. `drawn` maps each row to its space,
// for the keyboard; `quiet` is the active space while a page or an agent is current.
class PageSpaceList extends SpaceList {
  keyed(element, space) {
    this.drawn.set(element, space);
    return element.when(this.ringOn === space.id, el => el.child(ring(this.tokens)));
  }

  shade(t, on) {
    return el => on ? el.bg(this.quiet ? t.selected : t.solid) : el.hover(s => s.bg(t.hover));
  }

  row(r, t, fill, fromIndex, sp) {
    const { w, g, tree } = r;
    const rt = w.active && !this.quiet ? current(t) : t;
    const el = row(`space-${w.id}`, false).tooltip(w.name).text_color(rt.foreground).when(true, this.shade(t, w.active));
    this.draggable(el, r, rt.accent, fromIndex, sp)
      .when(tree, el => el.pl(36).child(svg("mods/workspace-chrome/branch.svg").size(13).flex_none().text_color(rt.dim)))
      .when(!tree, el => el.child(spaceMark(w.name, fill, 10)))
      .child(div().flex_initial().min_w(48).truncate().child(tree ? w.name : shownName(w.name)))
      .child(g ? this.gitTail(g, tree, w.name, rt) : div().flex_1());
    return this.keyed(el, w);
  }

  compact({ w }, t, fill) {
    const el = row(`space-${w.id}`, true).tooltip(w.name).when(true, this.shade(t, w.active))
      .text_color(w.active && !this.quiet ? t.solid_foreground : t.foreground)
      .on_click(() => run("space.select", { id: w.id }))
      .on_mouse_down("right", () => this.menu(w))
      .child(spaceMark(w.name, fill, 10));
    return this.keyed(el, w);
  }
}

export class PagesSidebar {
  constructor(part, cx, persist) {
    this.part = part;
    if (part === "top" && !checking()) this.fitted = null;
    if (part !== "lists") return;
    this.spaces = new PageSpaceList(cx, persist);
    this.spaces.drawn = new Map();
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
    const move = {
      down: () => this.select(this.items[(at + 1) % count]),
      up: () => this.select(this.items[(Math.max(at, 0) + count - 1) % count]),
      home: () => this.select(this.items[0]),
      end: () => this.select(this.items[count - 1]),
      enter: () => this.items[at]?.act(),
      space: () => this.items[at]?.act(),
      right: () => run("pane.go", { direction: "right" }),
      escape: () => run("pane.go", { direction: "right" }),
      l: e.modifiers?.alt ? () => run("pane.go", { direction: "right" }) : null,
    }[e.key];
    if (!move) return;
    move();
    cx.stop_propagation();
    cx.notify();
  }

  search(t, folded) {
    const mac = window()?.platform === "macos";
    const hint = formatShortcut(keys().find(k => k.section === "global" && k.action === "app.palette")?.keys, mac);
    return h_flex().id("sidebar-search").h(34).min_w(0).items_center().gap(10).cursor_pointer().tooltip("Search or run")
      .text_color(t.dim).bg(t.background).hover(s => s.bg(t.hover))
      .when(folded, el => el.w_full().flex_none().justify_center())
      .when(!folded, el => el.flex_1().pl(6).pr(10))
      .on_mouse_down("left", stop).on_click(() => run("app.palette"))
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
    const fold = iconButton(t, "sidebar-fold", "sidebar", folded ? "Unfold the sidebar" : "Fold the sidebar", toggleSidebar);
    if (folded) return v_flex().size_full().pt(lights ? 36 : 10).pb(8).gap(4).items_center().text_color(t.foreground)
      .child(this.search(t, true)).child(fold.w_full().h(34));
    return h_flex().size_full().pt(10).pb(8).pl(10).pr(8).gap(4).items_center().text_size(15).text_color(t.foreground)
      .when(lights, el => el.justify_end())
      .when(!lights, el => el.child(this.search(t, false)))
      .child(fold);
  }

  foot(t, folded) {
    const machine = spaces().find(s => s.active)?.machine ?? null;
    const machines = () => openOverlay({ mod: "sheet-side", kind: "popup", width: 220, height: 320, props: { menu: "machines" } });
    const buttons = [
      iconButton(t, "sidebar-settings", "settings", "Settings", () => run("app.settings")),
      iconButton(t, "sidebar-machines", machine ? "server" : "monitor", machine ?? "This computer", machines),
    ];
    return h_flex().size_full().pt(6).items_start().border_t(1).border_color(t.border).text_color(t.foreground)
      .when(folded, el => el.justify_center())
      .when(!folded, el => el.px(9).gap(2))
      .children(folded ? buttons.map(button => button.w(24)) : buttons);
  }

  // Adds a row the keyboard stops at.
  stop(children, key, element, act) {
    this.items.push({ key, index: children.length, act });
    children.push(element);
  }

  ringFor(t, key) {
    return el => this.selected === key && this.handle.is_focused() ? el.child(ring(t)) : el;
  }

  // What the window shows: the focused pane's page, else its agent, else the space.
  currentKey(work) {
    const focus = focused();
    const mod = panes().find(pane => pane.pane === focus?.pane)?.mod;
    if (pages().some(page => page.mod === mod)) return `page:${mod}`;
    const address = focus?.shown ?? focus?.terminal;
    if (work.some(agent => agent.address === address)) return `agent:${address}`;
    return `space:${spaces().find(s => s.active)?.id}`;
  }

  pageRow(t, page, folded) {
    const key = `page:${page.mod}`;
    const on = this.current === key;
    const count = page.count > 0 ? h_flex().flex_none().items_center().bg(t.red).text_color(t.red_foreground)
      .text_size(13).font_semibold().px(folded ? 4 : 7).h(folded ? 16 : 20)
      .when(folded, el => el.absolute().top(0).right(3))
      .child(String(page.count)) : null;
    return row(`page-${page.mod}`, folded).tooltip(page.name)
      .when(on, el => el.bg(t.solid).text_color(t.solid_foreground))
      .when(!on, el => el.hover(s => s.bg(t.hover)))
      .on_click(() => run("page.open", { name: page.name, mod: page.mod }))
      .child(svg(page.icon).size(18).flex_none())
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(page.name)))
      .when(Boolean(count), el => el.child(count))
      .when(true, this.ringFor(t, key));
  }

  agentRow(t, agent, folded) {
    const key = `agent:${agent.address}`;
    const on = this.current === key;
    return row(`agent-${agent.address}`, folded).tooltip(folded ? agent.name : agent.title || agent.name)
      .when(on, el => el.bg(t.solid).text_color(t.solid_foreground))
      .when(!on, el => el.hover(s => s.bg(t.hover)))
      .on_click(() => openAgent(agent.address))
      .child(agentMark(t, agent.mark))
      .when(!folded, el => el.child(div().flex_1().min_w(0).truncate().child(agent.name)))
      .when(true, this.ringFor(t, key));
  }

  heading(t, title) {
    return h_flex().flex_none().pt(16).pr(8).pb(4).pl(14).items_center().text_size(14).font_medium().text_color(t.dim)
      .child(div().flex_1().child(title));
  }

  // The running agents, in the order the agent commands count them.
  work() {
    const rows = workRows(terminals(), agents(), panes(), spaces());
    setAgentOrder(rows.map(agent => agent.address));
    return rows;
  }

  spaceRows(t, folded, children) {
    this.spaces.tokens = t;
    this.spaces.quiet = !this.current.startsWith("space:");
    this.spaces.ringOn = this.handle.is_focused() && this.selected?.startsWith("space:") ? this.selected.slice(6) : null;
    this.spaces.drawn = new Map();
    for (const element of this.spaces.rows(t, folded, spaces())) {
      const space = this.spaces.drawn.get(element);
      if (space) this.stop(children, `space:${space.id}`, element, () => run("space.select", { id: space.id }));
      else children.push(element);
    }
  }

  children(t, folded) {
    const work = this.work();
    this.current = this.currentKey(work);
    this.items = [];
    const children = [];
    if (!folded && underLights()) children.push(h_flex().flex_none().px(10).pb(8).child(this.search(t, false)));
    for (const page of pages()) {
      this.stop(children, `page:${page.mod}`, this.pageRow(t, page, folded), () => run("page.open", { name: page.name, mod: page.mod }));
    }
    if (!folded) {
      const add = () => run("space.new");
      const heading = this.heading(t, "Spaces").child(iconButton(t, "sidebar-add-space", "plus", "Add a space", add)
        .relative().when(true, this.ringFor(t, "add-space")));
      this.stop(children, "add-space", heading, add);
    }
    this.spaceRows(t, folded, children);
    if (!folded && work.length) children.push(this.heading(t, "Agents"));
    for (const agent of work) {
      this.stop(children, `agent:${agent.address}`, this.agentRow(t, agent, folded), () => openAgent(agent.address));
    }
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
        if (e.pressed_button === "left" || this.spaces.pressed === null) return;
        this.spaces.pressed = this.spaces.over = null;
        cx.notify();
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
