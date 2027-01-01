// The controls of the page, and the row that holds one.
import { div, svg } from "gpui-kit";
import { h_flex, v_flex, Input, Popup, Textarea, TextView } from "gpui-base";
import { settings } from "herdr";
import { commandText, dotted, isUnder, listed, moved, same, tomlText, withEntry, withLevel, withoutEntry, words } from "./values.js";
import { grid } from "./grid.js";
import { baselineSkills, baseName, fullPath, onlyIn } from "./library.js";
import { HARNESSES, missingReviewers, pairName, reviewerCells } from "./settings.js";

export const icon = (name, size = 18) => svg(`mods/config/${name}.svg`).size(size).flex_none();
let monoFont = "JetBrains Mono";
// Reads the font once for a draw, because `settings()` converts every setting of the window.
export function readFont() {
  monoFont = settings().font_family ?? "JetBrains Mono";
}
export const mono = el => el.font_family(monoFont);
const GOLD = "ring";
// The width of a digit at the size of the page's text.
const DIGIT = 8.4;
const hour = h => `${String(h).padStart(2, "0")}:00`;
const percent = share => Math.round(share * 100);

// The mark of who acts in a step.
export function mark(t, who, { size = 10, isOnSolid = false } = {}) {
  if (who === "you") return div().size(size).flex_none().bg(t.red);
  if (who === "agent") return div().size(size).flex_none().rounded_full().bg(t.working);
  if (who === "aeon") return svg("mods/sheet-side/triangle.svg").size(size + 1).flex_none().text_color(t.yellow);
  return div().size(size).flex_none().rounded_full().border_2().border_color(isOnSolid ? t.solid_foreground : t.muted);
}

export class Controls {
  constructor(page) {
    this.page = page;
    // The menu that is open: its id, and the option that the arrow keys are on.
    this.menu = null;
    // The model menus where the person chose to type a name.
    this.typed = new Set();
  }

  // Anything to press. `act` runs after what is typed elsewhere is taken.
  press(id, act, { title, label, isOff } = {}) {
    const el = div().id(id).flex_none();
    if (title) el.tooltip(title);
    if (label || title) el.accessibility_label(label ?? title);
    if (isOff) return el;
    return el.role("button").tab_index(0).cursor_pointer()
      .when(this.page.byKeyboard, el => el.focus(s => s.bg(this.page.t[GOLD])))
      .on_click((_e, cx) => this.page.press(act, cx));
  }

  button(id, label, act, more = {}) {
    const { t } = this.page;
    return this.press(id, act, more).px(10).py(5).bg(t.raised).text_color(t.foreground).when(more.isOff, el => el.opacity(0.4))
      .when(!more.isOff, el => el.hover(s => s.bg(t.hover))).child(label);
  }

  iconButton(id, name, title, act, more = {}) {
    const { t } = this.page;
    return this.press(id, act, { title, ...more }).p(6).when(more.isOff, el => el.opacity(0.35))
      .when(!more.isOff, el => el.hover(s => s.bg(t.hover))).child(icon(name));
  }

  // One of several choices, side by side.
  choice(id, label, on, act, own = true) {
    const { t } = this.page;
    return this.press(id, act).px(10).py(5).bg(on ? own ? t.solid : t.selected : t.raised)
      .when(on, el => el.text_color(own ? t.solid_foreground : t.foreground).aria_selected(true))
      .when(!on, el => el.hover(s => s.bg(t.hover))).child(label);
  }

  picks(children) {
    return h_flex().flex_wrap().gap(2).children(children);
  }

  flag(id, on, label, act) {
    const { t } = this.page;
    return this.press(id, act, { label }).role("switch").aria_selected(on).w(46).h(24).p(3).flex().bg(on ? t.solid : t.selected)
      .when(on, el => el.justify_end()).child(div().size(18).bg(on ? t.background : t.muted));
  }

  // A box of text on one line.
  text(id, spec, style = el => el.w_full().max_w(420)) {
    const { t, fields } = this.page;
    const state = fields.ask(id, spec);
    // A text box has no centered text, so a number gets the space on the left of its digits as padding.
    const side = spec.width ? Math.max(4, (spec.width - DIGIT * (fields.typed(id) || spec.value || spec.placeholder || "").length) / 2) : 10;
    const frame = style(div().id(id).h(35).min_w(0).pl(side).pr(spec.width ? 0 : side).flex().items_center().bg(t.raised).cursor_text());
    return frame.child(state ? Input.new(state).w_full().text_size(spec.isCode ? 13.5 : 15).text_color(spec.color ?? t.foreground) : spec.value);
  }

  // A box of text on several lines.
  lines(id, spec) {
    const { t, fields } = this.page;
    const state = fields.ask(id, { rows: 3, grows: 14, ...spec });
    const frame = div().id(id).w_full().min_h(44).px(11).py(9).bg(t.raised).cursor_text().when(spec.isCode, el => mono(el).line_height(1.6));
    return frame.when(state !== null, el => el.child(Textarea.new(state).w_full().text_size(spec.isCode ? 13.5 : 15).text_color(t.foreground)
      .when(spec.height !== undefined, area => area.h(spec.height))));
  }

  // A menu of `options`, each `[value, label]`, or `{ head }` for the name of a group.
  select(id, options, value, choose, { width, label, show } = {}) {
    const { t } = this.page;
    const isOpen = this.menu?.id === id;
    const shown = show ?? options.find(option => Array.isArray(option) && same(option[0], value))?.[1] ?? String(value ?? "");
    const trigger = this.press(id, () => {}, { label }).role("combo_box").h(35).pl(10).pr(5).gap(3).flex().items_center().bg(t.raised)
      .hover(s => s.bg(t.hover)).when(width !== undefined, el => el.w(width))
      .on_mouse_down("left", (_e, cx) => {
        // The press closed the open menu already.
        if (this.closedAt?.id === id && Date.now() - this.closedAt.time < 300) return;
        this.page.press(() => this.open(id, options, value, choose), cx);
      })
      .on_key_down((e, cx) => {
        if (isOpen || !["enter", "space", "down"].includes(e.key)) return;
        cx.stop_propagation();
        this.page.press(() => this.open(id, options, value, choose), cx);
      })
      .child(div().flex_1().min_w(0).truncate().child(shown)).child(icon("down", 14));
    return Popup.new(`${id}-menu`, trigger).when(isOpen, el => el.content(this.options(options, value)));
  }

  open(id, options, value, choose) {
    const at = options.findIndex(option => Array.isArray(option) && same(option[0], value));
    this.menu = { id, options, choose, at: Math.max(at, options.findIndex(Array.isArray)) };
    this.page.menuFocus.focus();
  }

  close() {
    this.closedAt = { id: this.menu?.id, time: Date.now() };
    this.menu = null;
  }

  pick(index, cx) {
    const { options, choose } = this.menu;
    this.menu = null;
    this.page.handle.focus();
    this.page.press(() => choose(options[index][0]), cx);
  }

  step(by) {
    const { options, at } = this.menu;
    let next = at;
    do next = (next + by + options.length) % options.length; while (!Array.isArray(options[next]) && next !== at);
    this.menu.at = next;
    this.page.menuScroll.scroll_to_item(next);
  }

  menuKey(e, cx) {
    const moves = { down: () => this.step(1), up: () => this.step(-1), enter: () => this.pick(this.menu.at, cx), escape: () => { this.close(); this.page.handle.focus(); } };
    if (!this.menu || !moves[e.key]) return;
    moves[e.key]();
    cx.stop_propagation();
    cx.notify();
  }

  options(options, value) {
    const { t, menuFocus, menuScroll } = this.page;
    return v_flex().id("config-options").role("list_box").track_focus(menuFocus).on_key_down((e, cx) => this.menuKey(e, cx))
      .on_mouse_down_out((_e, cx) => { this.close(); cx.notify(); })
      .track_scroll(menuScroll).overflow_y_scroll().min_w(140).max_h(360).border_1().border_color(t.border).bg(t.popover).text_color(t.foreground)
      .children(options.map((option, i) => Array.isArray(option)
        ? div().id(`config-option-${i}`).role("list_box_option").flex_none().px(12).py(5).cursor_pointer().bg(i === this.menu.at ? t.selected : t.popover)
          .hover(s => s.bg(t.hover)).when(same(option[0], value), el => el.font_semibold()).on_click((_e, cx) => this.pick(i, cx)).child(option[1])
        : div().flex_none().px(12).pt(8).pb(2).text_size(13).text_color(t.muted).child(option.head)));
  }

  // Numbers -------------------------------------------------------------------

  number(id, { shown, label, placeholder, isWide, isCompact, step, type }) {
    const { t } = this.page;
    const side = isCompact ? 28 : 32;
    const width = isCompact ? 40 : isWide ? 84 : 58;
    const less = this.press(`${id}-less`, () => step(-1), { label: `Less, ${label}` }).w(side).h(35).flex().items_center().justify_center().hover(s => s.bg(t.hover)).child("−");
    const more = this.press(`${id}-more`, () => step(1), { label: `More, ${label}` }).w(side).h(35).flex().items_center().justify_center().hover(s => s.bg(t.hover)).child("+");
    return h_flex().flex_none().bg(t.raised).child(less)
      .child(this.text(id, { value: shown, placeholder, commit: type, width, color: this.color }, el => el.w(width))).child(more);
  }

  num(id, row, value, set) {
    const { x = 1, by = 1, least = 0, most = Infinity, unit, none } = row;
    const isPercent = row.type === "pct";
    const shown = value === null ? "" : isPercent ? percent(value) : value / x;
    const fit = n => Math.min(most, Math.max(least, n));
    const put = n => set(isPercent ? Math.min(100, Math.max(least, n)) / 100 : fit(Math.round(n * x)));
    const type = text => {
      const trimmed = text.trim();
      const n = Number(trimmed);
      if (!trimmed) set(null);
      else if (Number.isFinite(n) && n >= 0) put(n);
    };
    return h_flex().items_center().gap(row.isCompact ? 6 : 8).child(this.number(id, {
      shown: String(shown), label: row.name, placeholder: none, isWide: (none ?? "").length > 2, isCompact: row.isCompact, type,
      step: way => put((Number(shown) || 0) + way * (isPercent ? 5 : by)),
    })).when(isPercent || unit !== undefined, el => el.child(div().flex_none().text_color(this.page.t.muted).child(isPercent ? "%" : unit)));
  }

  // Thresholds, each with what happens at it. The last line says what happens below them.
  levels(id, row, value, set) {
    if (!value.length) return div();
    const last = value.length - 1;
    const withResult = (i, result) => set(value.map((level, j) => j === i ? { ...level, result } : level));
    const lines = value.map(({ at_least, result }, i) => h_flex().items_center().gap(12)
      .child(h_flex().w(206).flex_none().items_center().gap(8).children(i === last ? [`Below ${percent(value[i - 1]?.at_least ?? 1)}%`] : [
        div().w(56).child("At least"),
        this.number(`${id}-${i}`, { shown: String(percent(at_least)), label: `threshold ${i + 1}, ${row.name}`, step: way => set(moved(value, i, at_least + way * 0.05)), type: text => { const n = Number(text); if (Number.isFinite(n) && n > 0) set(moved(value, i, n / 100)); } }), "%"]))
      .child(this.select(`${id}-${i}-result`, row.of, result, picked => withResult(i, picked), { width: 210, label: `${row.name}, result ${i + 1}` }))
      .when(i < last && last > 1, el => el.child(this.iconButton(`${id}-${i}-remove`, "x", "Remove", () => set(value.filter((_, j) => j !== i)), { label: `Remove threshold ${i + 1}, ${row.name}` }))));
    const canAdd = (value.at(-2)?.at_least ?? 1) > 0.01;
    return v_flex().items_start().gap(8).children(lines).child(this.button(`${id}-add`, "Add a threshold", () => set(withLevel(value, row.of[1][0])), { isOff: !canAdd }));
  }

  // Lists ---------------------------------------------------------------------

  chip(id, label, { title, held, remove } = {}) {
    const { t } = this.page;
    const el = h_flex().id(id).items_center().pl(10).min_h(30).when(title !== undefined, el => el.tooltip(title));
    if (held) return el.pr(10).border_1().border_color(t.border).text_color(t.muted).child(label);
    return el.bg(t.raised).child(div().min_w(0).child(label)).child(this.iconButton(`${id}-remove`, "x", "Remove", remove, { label: `Remove ${label}` }));
  }

  adder(id, { name, hint, add }) {
    const { fields, t } = this.page;
    const commit = text => { if (text.trim()) add(text.trim()); };
    return h_flex().w_full().max_w(420).gap(4)
      .child(this.text(id, { value: "", placeholder: hint ?? "", commit, adds: true }, el => el.flex_1().min_w(150)))
      .child(this.press(`${id}-add`, () => {}, { label: `Add to ${name}` }).px(10).h(35).flex().items_center().bg(t.raised).text_color(this.color ?? t.foreground).hover(s => s.bg(t.hover))
        .on_mouse_down("left", (_e, cx) => fields.submit(id, cx)).child("Add"));
  }

  // Items in an order that counts, or one long item to a line.
  ordered(id, row, list, set, hasOrder) {
    const { t } = this.page;
    const swap = (i, j) => set(list.map((item, k) => k === i ? list[j] : k === j ? list[i] : item));
    const rows = list.map((item, i) => mono(h_flex().w_full().items_center().pl(10).min_h(28).bg(t.raised).text_size(13.5))
      .child(div().flex_1().min_w(0).py(4).child(item))
      .when(hasOrder, el => el.child(this.iconButton(`${id}-${i}-up`, "up", "Move up", () => swap(i, i - 1), { label: `Move ${item} up`, isOff: i === 0 }))
        .child(this.iconButton(`${id}-${i}-down`, "down", "Move down", () => swap(i, i + 1), { label: `Move ${item} down`, isOff: i === list.length - 1 })))
      .child(this.iconButton(`${id}-${i}-remove`, "x", "Remove", () => set(list.filter((_, j) => j !== i)), { label: `Remove ${item}` })));
    return v_flex().w_full().max_w(420).gap(3).children(rows).child(this.adder(`${id}-new`, { name: row.name, hint: row.hint, add: item => { if (!list.includes(item)) set([...list, item]); } }));
  }

  list(id, row, list, set, held) {
    return h_flex().flex_wrap().gap(6).items_center()
      .children(held.map(item => this.chip(`${id}-held-${item}`, item, { held: true, title: "From Global" })))
      .children(list.map((item, i) => this.chip(`${id}-${i}`, item, { remove: () => set(list.filter((_, j) => j !== i)) })))
      .child(this.adder(`${id}-new`, { name: row.name, hint: row.hint, add: item => { if (!list.includes(item)) set([...list, item]); } }).w(290));
  }

  // The entries of the library that a role gets: its skills, or with `kind: "commands"` its commands.
  skills(id, row, list, set, held) {
    const { v, place, parts } = this.page;
    const kind = row.kind ?? "skills";
    held = held.filter(path => parts.library.gets([{ place: null, under: [] }], row.role, kind, fullPath(path)));
    // A person's own entries for this project alone stay on this computer.
    const mineKey = place === null || row.archon ? null : [...onlyIn(place).under, "agents", row.role, kind];
    const mine = mineKey ? v.value(null, mineKey) ?? [] : [];
    const setMine = items => v.set(null, mineKey, items.length ? items : null);
    const own = kind === "skills" ? baselineSkills(row.role).map(skill => skill.name) : [];
    const got = new Set([...own, ...held.map(baseName), ...mine.map(baseName), ...list.map(baseName)]);
    const offer = (head, entries) => {
      const left = entries.filter(entry => !got.has(entry.name));
      return left.length ? [{ head }, ...left.map(entry => [entry.path, entry.name])] : [];
    };
    const options = [...(place === null ? [] : offer("From this project", v.place(place)?.[kind] ?? [])), ...(place === null || mineKey ? offer("Yours", v.place(null)?.[kind] ?? []) : [])];
    const label = `Add a ${kind.slice(0, -1)}`;
    return h_flex().flex_wrap().gap(6).items_center()
      .children(own.map(name => this.chip(`${id}-own-${name}`, name, { held: true, title: "From egregore" })))
      .children(held.map(path => this.chip(`${id}-held-${path}`, baseName(path), { held: true, title: "From Global" })))
      .children(mine.map(path => this.chip(`${id}-mine-${path}`, baseName(path), { title: `${path}\nFor this project, on this computer only`, remove: () => setMine(mine.filter(item => item !== path)) })))
      .children(this.picked(id, list, items => {
        const added = items.find(item => !list.includes(item));
        const isMine = mineKey && added && (v.place(null)?.[kind] ?? []).some(entry => entry.path === added);
        if (isMine) setMine([...mine, added]); else set(items);
      }, { nameOf: baseName, options, label }));
  }

  // A chip for each entry of `list`, and a menu that adds one of `options`.
  picked(id, list, set, { nameOf, options, label }) {
    const chips = list.map((entry, i) => this.chip(`${id}-${i}`, nameOf(entry), { title: entry, remove: () => set(list.filter((_, j) => j !== i)) }));
    return options.length ? [...chips, this.select(`${id}-new`, options, null, entry => set([...list, entry]), { show: label, label })] : chips;
  }

  // The harnesses and models that `random` picks from, each written as `<harness>:<model>`.
  pairs(id, list, set) {
    const { models } = this.page;
    const options = HARNESSES.flatMap(([harness, name]) => {
      const left = [["", "Default model"], ...models.of(harness).map(model => [model, model])].map(([model, label]) => [`${harness}:${model}`, label]).filter(([pair]) => !list.includes(pair));
      return left.length ? [{ head: name }, ...left] : [];
    });
    return h_flex().flex_wrap().gap(6).items_center().children(this.picked(id, list, set, { nameOf: pairName, options, label: "Add a model" }));
  }

  // Who reviews the changes of each harness, and a warning for each reviewer that cannot start.
  reviewers(place) {
    const { v } = this.page;
    const rows = HARNESSES.map(([author, first]) => ({ first, cells: reviewerCells(v, place, author) }));
    return v_flex().w_full().max_w(860).mt(10).child(grid(this.page, "reviewer-table", { name: "Changes by", heads: rows[0].cells, rows, place }))
      .children(missingReviewers(v, place).map(text => this.alert(text)));
  }

  // The MCP servers that a harness has by name, and those that the file defines itself.
  servers(id, row, list, set, held) {
    const { v, place, ui } = this.page;
    const defined = p => ["agents", row.role, "mcp_servers"].concat(p);
    const own = this.definedServers(place, row.role);
    const global = place === null ? [] : this.definedServers(null, row.role);
    const known = new Set([...held, ...global, ...own, ...list]);
    const left = (v.place(null)?.servers ?? []).filter(name => !known.has(name));
    const chips = h_flex().flex_wrap().gap(6).items_center()
      .children([...held, ...global].map(name => this.chip(`${id}-held-${name}`, name, { held: true, title: "From Global" })))
      .children(list.map((name, i) => this.chip(`${id}-${i}`, name, { remove: () => set(list.filter((_, j) => j !== i)) })))
      .children(own.map(name => this.chip(`${id}-own-${name}`, name, { title: "Set up in this file", remove: () => v.removeTable(place, defined([name])) })));
    if (ui.server === id) return chips.child(this.newServer(id, defined));
    const options = [...left.map(name => [name, name]), ["+", "New server…"]];
    return chips.child(this.select(`${id}-new`, options, null, name => { if (name === "+") ui.server = id; else set([...list, name]); }, { show: "Add a server", label: "Add an MCP server" }));
  }

  definedServers(place, role) {
    const { v } = this.page;
    const key = ["agents", role, "mcp_servers"];
    const target = v.target(place, key);
    const names = new Set(v.value(place, key) ?? []);
    for (const change of v.changes()) {
      if (!isUnder(change, target)) continue;
      if (change.value === null) names.delete(change.key[3]);
      else names.add(change.key[3]);
    }
    return [...names];
  }

  newServer(id, defined) {
    const { v, place, ui, fields } = this.page;
    const [name, run] = [`${id}-name`, `${id}-run`];
    const add = () => {
      const [called, how] = [name, run].map(box => (fields.boxes.get(box)?.text ?? "").trim());
      if (!/^[A-Za-z0-9_-]+$/.test(called) || !how) {
        ui.serverError = how ? "A name has letters, numbers, - and _." : "Write a name, and a URL or a command.";
        return;
      }
      ui.server = ui.serverError = null;
      const isUrl = /^https?:\/\//.test(how);
      v.set(place, defined([called, isUrl ? "url" : "command"]), isUrl ? how : words(how));
    };
    const box = (box, placeholder, width) => this.text(box, { value: "", placeholder, adds: true, commit: add }, el => el.w(width));
    return v_flex().gap(4).child(h_flex().flex_wrap().gap(4).child(box(name, "Name", 130)).child(box(run, "URL or command", 260))
      .child(this.choice(`${id}-save`, "Add", true, add)).child(this.button(`${id}-cancel`, "Cancel", () => { ui.server = ui.serverError = null; })))
      .when(Boolean(ui.serverError), el => el.child(div().text_color(this.page.t.red_text).child(ui.serverError)));
  }

  // Hours of the day, in order, each with a button that takes it out.
  hours(id, row, list, set) {
    const left = Array.from({ length: 24 }, (_, h) => h).filter(h => !list.includes(h)).map(h => [h, hour(h)]);
    return h_flex().flex_wrap().gap(6).items_center()
      .children(list.map(h => this.chip(`${id}-${h}`, hour(h), { remove: () => set(list.filter(other => other !== h)) })))
      .when(left.length > 0, el => el.child(this.select(`${id}-new`, left, null, h => set([...list, h].sort((a, b) => a - b)), { show: "Add a time", label: `Add a time to ${row.name}` })));
  }

  // The entries of `role_slots` that a role falls back on, in their order. `add` and `remove` come with the row.
  chain(id, row) {
    const { v } = this.page;
    const fallbacks = v.slotsOf(row.role).slice(1);
    const lines = fallbacks.map((slot, i) => {
      const name = `fallback ${i + 1}`;
      const cell = field => this.slotCell(`${id}-${i}-${field.name}`, { ...field, name: `${field.name}, ${name}` });
      const move = (icon, by, isOff) => this.iconButton(`${id}-${i}-${icon}`, icon, `Move ${icon}`, () => v.moveSlot(slot, by), { label: `Move ${name} ${icon}`, isOff });
      return h_flex().flex_wrap().items_center().gap(4).children(row.fields(slot).map(cell))
        .child(move("up", -1, i === 0)).child(move("down", 1, i === fallbacks.length - 1))
        .child(this.iconButton(`${id}-${i}-remove`, "x", "Remove", () => row.remove(slot), { label: `Remove ${name}` }));
    });
    return v_flex().items_start().gap(6).children(lines).child(this.button(`${id}-add`, "Add fallback", row.add));
  }

  slotCell(id, cell) {
    const shown = this.shown(cell, null);
    return div().flex_none().text_color(shown.own ? this.page.t.foreground : this.page.t.muted).child(this.draw(id, cell, shown, shown.set));
  }

  // Models --------------------------------------------------------------------

  model(id, row, value, set, width = 290) {
    const { t, models } = this.page;
    const all = models.of(row.from);
    const now = value || "";
    if (this.typed.has(id)) {
      return h_flex().gap(4).child(this.text(id, { value: now, placeholder: "Model", commit: text => { this.typed.delete(id); set(text.trim() || null); } }, el => el.w(Math.max(width - 60, 120))))
        .child(this.press(`${id}-list`, () => this.typed.delete(id)).px(8).py(6).bg(t.raised).child("List"));
    }
    const named = all.filter(model => !model.includes("/")).map(model => [model, model]);
    const providers = [...new Set(all.filter(model => model.includes("/")).map(model => model.split("/")[0]))];
    const grouped = providers.flatMap(provider => [{ head: provider }, ...all.filter(model => model.startsWith(`${provider}/`)).map(model => [model, model.slice(provider.length + 1)])]);
    const isListed = !now || all.includes(now);
    const options = [["", row.falls ? `Default (${row.falls})` : "Default"], ...(isListed ? [] : [[now, now]]), ...named, ...grouped, ["\n", "Other…"]];
    return this.select(id, options, now, picked => { if (picked === "\n") this.typed.add(id); else set(picked || null); }, { width, label: row.name });
  }

  // One control ---------------------------------------------------------------

  // Draws the control of `row`. `set` takes its new value, and null puts it back to the default.
  draw(id, row, { value, own, held = [] }, set) {
    const { t, v, ui } = this.page;
    this.color = own ? t.foreground : t.muted;
    const shown = value ?? row.def;
    switch (row.type) {
      case "num": case "pct": return this.num(id, row, shown, set);
      case "levels": return this.levels(id, row, shown ?? [], set);
      case "flag": return this.flag(id, Boolean(shown), row.name, () => set(!shown));
      case "pick": return this.picks(row.of.map(([choice, name]) => this.choice(`${id}-${choice}`, name, same(choice, shown), () => set(choice), own)));
      case "tabs": return this.picks(row.of.map(([choice, name]) => this.choice(`${id}-${choice}`, name, choice === row.def, () => { ui.harness = choice; }, false)));
      case "some": {
        const on = shown ?? [];
        const toggled = choice => row.of.map(([name]) => name).filter(name => name === choice ? !on.includes(name) : on.includes(name));
        return this.picks([this.choice(`${id}-none`, row.none, !on.length, () => set([]), own),
          ...row.of.map(([choice, name]) => this.choice(`${id}-${choice}`, name, on.includes(choice), () => set(toggled(choice)), own))]);
      }
      case "menu": return h_flex().child(this.select(id, row.of, shown, picked => set(picked || null), { width: row.width, label: row.name }));
      case "hour": return this.select(id, Array.from({ length: 24 }, (_, h) => [h, hour(h)]), shown, set, { width: 110, label: row.name });
      case "model": return this.model(id, row, shown, set, row.width);
      case "list": return this.list(id, row, shown ?? [], items => set(items.length ? items : row.def?.length === 0 && own ? null : items), held);
      case "lines": return this.ordered(id, row, shown ?? [], set, false);
      case "order": return this.ordered(id, row, shown ?? [], set, true);
      case "hours": return this.hours(id, row, shown ?? [], items => set(items.length ? items : null));
      case "chain": return this.chain(id, row);
      case "skills": return this.skills(id, row, shown ?? [], items => set(items.length ? items : null), held);
      case "pairs": return this.pairs(id, shown ?? [], items => set(items.length ? items : null));
      case "servers": return this.servers(id, row, shown ?? [], items => set(items.length ? items : null), held);
      case "cmd": return mono(div().w_full()).child(this.text(id, { value: commandText(shown), placeholder: row.hint, isCode: true, color: this.color, live: true, commit: text => { set(text.trim() ? words(text) : null); } }));
      case "toml": return this.lines(id, { value: tomlText(shown), isCode: true, live: true, placeholder: "key = \"value\"", commit: text => { set(text.trim() ? text : null); } });
      case "go": return h_flex().gap(8).items_center().child(v.value(null, ["decision", "default"]) ?? "Not set").child(this.button(`${id}-go`, "Change in Global", () => this.page.go(null, row.to)));
      case "named": return this.adder(id, { name: row.name, hint: row.hint, add: name => { if (!v.names(null, row.key).includes(name)) v.set(null, row.first(name), row.first(name).at(-1) === "serve" ? [] : ""); } });
      case "file": return this.fileLines(id, row);
      // A GitHub ID is a number to the file. Other text stays, so that egregore can say what is wrong with it.
      case "id": return this.text(id, { value: String(shown ?? ""), color: this.color, live: true, commit: text => { const trimmed = text.trim(); const n = Number(trimmed); set(/^\d+$/.test(trimmed) && Number.isSafeInteger(n) ? n : trimmed || null); } });
      default: return this.text(id, { value: String(shown ?? ""), placeholder: row.hint, color: this.color, live: true, commit: text => { set(text.trim() || null); } });
    }
  }

  fileLines(id, row) {
    const { v, place } = this.page;
    const path = `${v.livePlace(place)?.root}/${row.file}`;
    const text = v.text(path);
    const list = listed(text);
    const set = next => {
      const added = next.find(entry => !list.includes(entry));
      const removed = list.find(entry => !next.includes(entry));
      v.setText(path, added ? withEntry(text, added) : withoutEntry(text, removed));
    };
    return this.ordered(id, row, list, set, false);
  }

  heading(text) {
    return div().mt(20).mb(4).text_size(18).font_semibold().child(text);
  }

  help(id, text) {
    const { t } = this.page;
    return div().max_w(650).line_height(1.55).text_color(t.muted).child(this.prose(id, text, t.muted));
  }

  // Text whose backticks hold code.
  prose(id, text, color) {
    return text.includes("`") ? TextView.markdown(id, text).text_color(color) : text;
  }

  alert(text) {
    const { t } = this.page;
    return div().w_full().max_w(860).mb(10).py(8).px(14).bg(t.raised).border_l_6().border_color(t.red).child(text);
  }

  // A row: the name, the control, the button that puts the default back, and the help below.
  row(row, { isStacked = false, place = this.page.place } = {}) {
    if (row.type === "head") return this.head(row);
    if (row.type === "reviewers") return this.reviewers(place);
    const shown = this.shown(row, place);
    const { t } = this.page;
    const id = `set-${place ?? "global"}-${shown.id}`;
    const isOwn = shown.own && !row.isFixed && !["go", "tabs", "named", "file", "chain"].includes(row.type);
    const name = v_flex().when(!isStacked, el => el.w(200).flex_none()).child(div().id(`${id}-name`).tooltip(shown.title).child(row.name))
      .when(shown.fromGlobal, el => el.child(div().text_size(13).text_color(t.muted).child("From Global")));
    const reset = div().w(30).flex_none().when(isOwn, el => el.child(div().text_color(t.muted).child(
      this.iconButton(`${id}-reset`, "reset", shown.hasGlobal ? "Use Global" : "Use the default", () => shown.set(null), { label: `Use the default for ${row.name}` }))));
    const control = div().flex_1().min_w(0).text_color(shown.own ? t.foreground : t.muted).child(this.draw(id, row, shown, shown.set));
    const line = isStacked
      ? v_flex().w_full().gap(6).child(name).child(h_flex().w_full().gap(6).items_center().child(control).child(reset))
      : h_flex().w_full().gap(16).items_center().child(name).child(control).child(reset);
    return v_flex().id(id).relative().w_full().max_w(860).min_h(52).justify_center().border_b_1().border_color(t.border)
      .when(Boolean(row.help), el => el.pt(14).pb(20).gap(10)).when(!row.help, el => el.py(9))
      .when(shown.isChanged, el => el.child(div().absolute().top(0).bottom(0).left(-13).w(3).bg(t[GOLD])))
      .child(line)
      .when(Boolean(row.warning), el => el.child(this.alert(row.warning ?? "")))
      .when(Boolean(shown.refusal), el => el.child(div().id(`${id}-refusal`).mt(6).text_color(t.red_text).child(shown.refusal)))
      .when(Boolean(row.help), el => el.child(this.help(`${id}-help`, row.help ?? "")));
  }

  head(row) {
    const { t, v } = this.page;
    return h_flex().w_full().max_w(860).mt(30).pb(12).border_b_1().border_color(t.border).items_center()
      .child(div().flex_1().text_size(18).font_semibold().child(row.name))
      .when(row.remove !== undefined, el => el.child(this.iconButton(`remove-${row.name}`, "x", "Remove", () => v.removeTable(null, row.remove), { label: `Remove ${row.name}` })));
  }

  // What a row shows, and how to change it: a setting, a field of a rule file, an entry of `role_slots`, a setting of an
  // archon, or a list in a file of its own. A row with `put` takes each new value itself, and `as` turns the value of the
  // file into the one that the control shows.
  shown(row, place) {
    const shown = this.found(row, place);
    return { ...shown, value: row.as ? row.as(shown) : shown.value, set: row.put ?? shown.set };
  }

  found(row, place) {
    const { v } = this.page;
    if (row.slot) return this.slotShown(row);
    if (row.type === "chain") return this.chainShown(row);
    if (row.archon) return this.archonShown(row);
    if (row.rule) {
      const own = row.rule.rule.options[row.key[0]] ?? null;
      const change = { path: row.rule.path, key: row.key };
      return { id: `${row.rule.path}-${row.key[0]}`, title: `${row.key[0]}\n${row.rule.path}`, value: own, own: own !== null, set: value => v.setRule(row.rule, row.key, value), isChanged: v.changes().some(c => c.path === change.path && same(c.key, change.key)), refusal: v.refusal(change.path, change.key) };
    }
    if (row.type === "file") {
      const path = `${v.livePlace(place)?.root}/${row.file}`;
      return { id: row.file, title: path, own: true, isChanged: v.draft.has(path), refusal: v.refusal(path), set: () => {} };
    }
    const at = row.on === "computer" ? null : place;
    const setting = v.read(at, row.key, row.inCi);
    const key = dotted(setting.key);
    const global = at === null ? null : v.place(null)?.settings[row.key[0] === "agents" ? dotted(row.key) : `defaults.${dotted(row.key)}`];
    const held = at !== null && row.key[0] === "agents" ? v.value(null, row.key) ?? [] : [];
    return {
      ...setting, id: key, title: `${key}\n${setting.path}`, held: Array.isArray(held) ? held : [],
      hasGlobal: global?.source === "file" && !(row.inCi && v.place(at)?.ci),
      refusal: v.refusal(setting.path, setting.key),
      set: value => row.type === "toml" && value !== null ? v.setToml(at, row.key, value) : this.setting(at, row, value),
    };
  }

  slotShown(row) {
    const { v } = this.page;
    const { slot, field } = row;
    const { path } = v.livePlace(null);
    const value = slot.fields[field] ?? null;
    const isAt = ({ path: at, key }) => at === path && key?.[0] === "role_slots" && key[1] === slot.index && (key.length === 2 || key[2] === field);
    return { id: `role_slots-${slot.index}-${field}`, title: `role_slots.${field}\n${path}`, value, own: value !== null, isChanged: v.changes().some(isAt),
      refusal: v.refusal(path, ["role_slots", slot.index, field]) ?? (field === "harness" ? v.refusal(path, ["role_slots", slot.index]) : null),
      // No entry can be without a harness.
      set: next => next === null && field === "harness" ? v.removeSlot(slot) : this.slot(row, next) };
  }

  chainShown(row) {
    const { v } = this.page;
    const { path } = v.livePlace(null);
    const [first] = v.slotsOf(row.role);
    const isChanged = v.changes().some(change => change.path === path && change.key?.[0] === "role_slots" && change.key[1] !== first?.index && v.slotRole(change) === row.role);
    return { id: `fallbacks-${row.role}`, title: `role_slots\n${path}`, value: null, own: true, isChanged, refusal: null };
  }

  archonShown(row) {
    const { v } = this.page;
    const { archon, key } = row;
    const setting = v.readArchon(archon, key);
    return { ...setting, id: `${archon.full_name}-${dotted(key)}`, title: `${dotted(setting.key)}\n${setting.path}`, held: [], hasGlobal: false,
      refusal: v.refusal(setting.path, setting.key), set: value => this.archonSetting(row, value) };
  }

  // An archon that changes harness keeps its model only if the new one has it, as an entry of `role_slots` does.
  archonSetting({ archon, key }, value) {
    const { v, models } = this.page;
    const offered = key[0] === "harness" ? models.of(value) : [];
    v.setArchon(archon, key, value);
    if (key[0] !== "harness") return;
    const written = name => archon.settings[name]?.source === "file" ? archon.settings[name].value : null;
    const model = written("model");
    v.setArchon(archon, ["model"], value !== null && model && (written("harness") === value || offered.includes(model)) ? model : null);
  }

  // A harness that the file does not have yet needs both of its slot counts with any other key.
  setting(place, row, value) {
    const { v } = this.page;
    v.set(place, row.key, value);
    if (row.key[0] !== "harnesses" || value === null) return;
    for (const key of ["daytime_slots", "nighttime_slots"]) if (v.value(null, ["harnesses", row.key[1], key]) === null) v.set(null, ["harnesses", row.key[1], key], 0);
  }

  // A model belongs to one harness, so an entry that changes harness keeps its model only if the new one has it.
  slot(row, value) {
    const { v, models } = this.page;
    // Once the entry is on the new harness, the menu counts the entry's own model as one of that harness.
    const offered = row.field === "harness" ? models.of(value) : [];
    v.setSlot(row.slot, row.field, value);
    if (row.field !== "harness") return;
    const slot = v.slots().find(slot => slot.index === row.slot.index);
    const written = v.entry(v.livePlace(null), ["role_slots", slot.index]);
    const isKept = written?.model && (written.harness === value || offered.includes(written.model));
    v.setSlot(slot, "model", isKept ? written.model : null);
  }
}
