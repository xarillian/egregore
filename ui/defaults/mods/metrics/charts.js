// Draws the charts.
import { PathBuilder, div } from "gpui-kit";
import { Popup, h_flex, v_flex, v_virtual_list } from "gpui-base";
import { colorOf, heatOf } from "./colors.js";
import { exact, isWork, short, word } from "./labels.js";
import { scale } from "./shape.js";
import { NAMES } from "./sql.js";

const PLOT_HEIGHT = 190;
const AXIS_WIDTH = 46;
const ROW_HEIGHT = 30;
const TABLE_HEIGHT = 420;
const CUT_WIDE = 16;
const CUT = 10;
// A grid draws each of its cells, and the page has 50 ms for a draw. The rows hold a range of 30 days.
const GRID = { rows: 30, columns: 16 };
// About the width of a character of the page's text, for columns that must be as wide in the head as in the rows.
const LETTER = 7.6;
const WIDEST = 380;

const printed = (shaped, value) => shaped.isPercent ? `${value.toFixed(1)}%` : short(value);

// A long list shows its first rows. One that would hide three rows or fewer shows them all.
function cutAt(count, isShort) {
  const most = isShort ? CUT : CUT_WIDE;
  return count > most + 3 ? most : count;
}

function nameOf({ shaped, names }, key, isLong = true) {
  const work = key === null ? null : names.get(shaped.by);
  if (!work) return word(shaped.by, key);
  return isLong ? work.long(key) : work.short(key);
}

// What a mark stands for: a head, then each value with its name and color.
function valuesOf(found, item) {
  const { shaped } = found;
  const parts = shaped.names.map((name, i) => ({ value: item.parts[i], text: printed(shaped, item.parts[i]), name: name.label, hue: name.hue }));
  const isWhole = !shaped.names.length || (!shaped.isStacked && !found.isLine);
  const rows = isWhole ? [{ text: printed(shaped, item.value), name: shaped.valueName, hue: 0 }] : parts.filter(({ value }) => value);
  return { head: nameOf(found, item.key), rows };
}

const spoken = ({ head, rows }) => `${head}: ${rows.length ? rows.map(({ text, name }) => `${text} ${name}`).join(", ") : "0"}`;

// The marks of `found` that the pointer and the keyboard can stop at, by key.
export function marksOf(found, chart) {
  if (!found.shaped?.list || !["bars", "columns", "line"].includes(chart.type)) return [];
  return marked(found, chart).map(({ key }) => `${chart.id}:${key}`);
}

// The items that get a mark: the first ones of a long list, or its newest days.
function marked({ shaped: { list, by } }, chart) {
  if (by !== "day") return list.slice(0, cutAt(list.length, isWork(by) && !chart.wide));
  return chart.type === "bars" ? list.slice(-cutAt(list.length, false)) : list;
}

const share = (value, top) => `${top > 0 ? Math.max(0, 100 * value / top) : 0}%`;

export class Charts {
  constructor(page) {
    this.page = page;
    this.sheets = new WeakMap();
  }

  get t() {
    return this.page.t;
  }

  color(hue) {
    return colorOf(this.page.colors, hue);
  }

  // Draws `found` as `type`, which is "table" for a chart that is shown as one.
  draw(chart, found, type) {
    const { shaped } = found;
    if (shaped.total !== undefined) return [this.number(chart, printed(shaped, shaped.total))];
    const drawn = shaped.columns ? this.raw(chart, found) : this[type](chart, { ...found, isLine: type === "line" });
    return [...drawn, ...(shaped.cutAt ? [this.quiet(`Only the first ${exact(shaped.cutAt)} rows are shown.`).id(`cut-${chart.id}`)] : [])];
  }

  quiet(text) {
    return div().mt(6).text_size(14).text_color(this.t.muted).child(text);
  }

  number(chart, text) {
    return div().id(`number-${chart.id}`).mt(4).text_size(52).line_height(1.1).font_semibold().child(text);
  }

  legend(chart, names) {
    if (names.length < 2) return [];
    return [h_flex().id(`legend-${chart.id}`).role("list").mt(8).flex_wrap().gap_x(16).gap_y(4).text_size(14).children(names.map(({ label, hue }) =>
      h_flex().role("list_item").items_center().gap(7).child(div().size(10).flex_none().bg(this.color(hue))).child(label)))];
  }

  // Makes `el` a mark that shows its values while the pointer or the keyboard is on it. The box opens over `spot`, which
  // must lie above the mark, because a box over the pointer would end the hover that shows it.
  mark(el, id, values, spot) {
    const { page, t } = this;
    const handle = page.handles.get(id);
    const isShown = page.markShown === id;
    el.id(`mark-${id}`).role("image").accessibility_label(spoken(values)).tab_index(0).on_hover((isOn, cx) => page.hover(id, isOn, cx))
      .hover(s => s.bg(t.raised));
    if (handle) el.track_focus(handle);
    if (!isShown) return el;
    const outline = page.focused === id ? [div().absolute().inset_0().border_2().border_color(t.ring)] : [];
    return el.bg(t.raised).children(outline).child(Popup.new("metrics-values", div().size(1)).anchor("bottom_left").absolute().left(spot.left).top(spot.top)
      .content(div().pb(6).child(this.box(values))));
  }

  box({ head, rows }) {
    const { t } = this;
    return v_flex().id("metrics-tip").max_w(340).px(11).py(7).bg(t.solid).text_color(t.solid_foreground).text_size(14).line_height(1.4)
      .child(div().child(head)).children(rows.map(({ text, name, hue }) => h_flex().items_center().gap(8)
        .child(div().w(12).h(3).flex_none().bg(this.color(hue))).child(div().min_w(34).font_semibold().child(text)).child(div().opacity(0.8).child(name))));
  }

  // The colored parts of a bar or a column, the first of them at its start.
  segments(shaped, { parts, value }) {
    if (!shaped.isStacked) return value > 0 ? [{ share: 1, hue: 0 }] : [];
    return shaped.names.map(({ hue }, i) => ({ share: value > 0 ? parts[i] / value : 0, hue })).filter(({ share }) => share > 0);
  }

  segment({ share, hue }) {
    // The shares of a bar add up to 1, and a sum below 1 would leave a part of it empty.
    return div().flex_grow(100 * share).flex_shrink(1).flex_basis(0).bg(this.color(hue));
  }

  bars(chart, found) {
    const { shaped } = found;
    const list = marked(found, chart);
    const top = Math.max(...list.map(({ value }) => value), 0);
    const isLong = isWork(shaped.by);
    const rows = list.map(item => {
      const parts = this.segments(shaped, item);
      const run = h_flex().h(14).flex_none().gap(2).w(share(item.value, top))
        .children(parts.map((part, i) => this.segment(part).h_full().min_w(1).when(i === parts.length - 1, el => el.rounded_r(4))));
      const row = h_flex().relative().w_full().min_h(26).items_center().gap(12)
        .child(div().w(isLong ? "44%" : "36%").min_w(isLong ? 120 : 90).flex_none().truncate().child(nameOf(found, item.key)))
        .child(h_flex().flex_1().min_w(0).items_center().gap(8).pr(52).child(run).child(div().flex_none().mr(-52).text_size(14).whitespace_nowrap().child(printed(shaped, item.value))));
      return this.mark(row, `${chart.id}:${item.key}`, valuesOf(found, item), { left: isLong ? "44%" : "36%", top: 0 });
    });
    return [
      ...(shaped.isStacked ? this.legend(chart, shaped.names) : []),
      v_flex().id(`bars-${chart.id}`).mt(10).w_full().gap(1).children(rows),
      ...this.more(found, list),
    ];
  }

  more({ shaped }, list) {
    const count = shaped.list.length - list.length;
    return count ? [this.quiet(`${count} more in the table`)] : [];
  }

  // The axes around `inner`, which fills the area between them.
  plot(found, list, { top, ticks }, inner) {
    const { t } = this;
    const isByDay = found.shaped.by === "day";
    const every = isByDay ? Math.ceil(list.length / 8) : 1;
    // The label of a day is wider than its slot, and has the slots without one beside it.
    const label = text => isByDay ? div().absolute().top(4).left(-60).right(-60).flex().justify_center().whitespace_nowrap().child(text) : div().pt(4).px(2).truncate().text_center().child(text);
    const at = tick => share(tick, top);
    return h_flex().mt(16).w_full().text_size(13).line_height(1.4).text_color(t.muted).items_start()
      .child(div().relative().flex_none().w(AXIS_WIDTH).h(PLOT_HEIGHT).children(ticks.map(tick =>
        div().absolute().right(8).bottom(at(tick)).mb(-9).h(18).child(printed(found.shaped, tick)))))
      .child(v_flex().flex_1().min_w(0)
        .child(div().relative().w_full().h(PLOT_HEIGHT).children(ticks.map(tick => div().absolute().left(0).right(0).h(1).bottom(at(tick)).bg(t.border))).children(inner))
        .child(h_flex().w_full().h(22).items_start().children(list.map(({ key }, i) => div().flex_1().min_w(0).relative().children(i % every ? [] : [label(nameOf(found, key, false))])))));
  }

  // One tall mark for each name, side by side over the plot.
  slots(chart, found, list, draw) {
    return h_flex().absolute().inset_0().children(list.map(item =>
      this.mark(draw(div().relative().flex_1().min_w(0).h_full(), item), `${chart.id}:${item.key}`, valuesOf(found, item), { left: "50%", top: 0 })));
  }

  columns(chart, found) {
    const { shaped } = found;
    const list = marked(found, chart);
    const axis = scale(Math.max(...list.map(({ value }) => value)));
    const slots = this.slots(chart, found, list, (slot, item) => {
      const parts = this.segments(shaped, item).reverse();
      return slot.flex().flex_col().justify_end().items_center().child(v_flex().w_full().px(2).items_center().h(share(item.value, axis.top))
        .child(v_flex().w_full().max_w(24).h_full().gap(2).children(parts.map((part, i) => this.segment(part).w_full().min_h(1).when(i === 0, el => el.rounded_t(4))))));
    });
    return [...(shaped.isStacked ? this.legend(chart, shaped.names) : []), this.plot(found, list, axis, [slots]).id(`columns-${chart.id}`), ...this.more(found, list)];
  }

  line(chart, found) {
    const { names } = found.shaped;
    const list = marked(found, chart);
    const lines = names.length ? names.map(({ hue }, i) => ({ hue, values: list.map(({ parts }) => parts[i]) })) : [{ hue: 0, values: list.map(({ value }) => value) }];
    const axis = scale(Math.max(...lines.flatMap(({ values }) => values)));
    const drawn = lines.map(({ hue, values }) => globalThis.window.paint_path(linePath(values, axis.top), this.color(hue)).absolute().inset_0().size_full());
    // A value below 0 is under the plot, where the next chart is.
    const inside = div().absolute().inset_0().overflow_hidden().children(drawn);
    return [...this.legend(chart, names), this.plot(found, list, axis, [inside, this.slots(chart, found, list, slot => slot)]).id(`line-${chart.id}`), ...this.more(found, list)];
  }

  grid(chart, found) {
    const { t, page } = this;
    const { shaped } = found;
    const allUsed = shaped.names.map((_, i) => i).filter(i => shaped.list.some(({ parts }) => parts[i]));
    const used = allUsed.slice(0, GRID.columns);
    const allRows = shaped.list.filter(({ value }) => value);
    const rows = shaped.by === "day" ? allRows.slice(-GRID.rows) : allRows.slice(0, GRID.rows);
    const hidden = [[allRows.length - rows.length, "row"], [allUsed.length - used.length, "column"]].filter(([count]) => count)
      .map(([count, unit]) => `${count} more ${unit}${count === 1 ? "" : "s"}`);
    const top = Math.max(...rows.flatMap(({ parts }) => parts), 0);
    const name = key => nameOf(found, key, false);
    const first = widthOf(rows.map(({ key }) => name(key)));
    const widths = shaped.names.map(({ label }) => widthOf([label]));
    const column = i => div().flex_grow(widths[i]).flex_shrink(0).flex_basis(widths[i]).min_w(0);
    const cell = (item, i) => {
      const value = item.parts[i];
      const [ground, ink] = page.colors.heat[heatOf(value, top)];
      return column(i).p(4).text_center().bg(ground).text_color(ink)
        .role("cell").accessibility_label(`${name(item.key)}, ${shaped.names[i].label}: ${printed(shaped, value)}`).child(value ? printed(shaped, value) : "");
    };
    const head = h_flex().w_full().gap(2).items_end().text_size(14).text_color(t.muted).font_medium().child(div().w(first).flex_none())
      .children(used.map(i => column(i).px(8).py(4).text_right().child(shaped.names[i].label)));
    return [div().id(`grid-${chart.id}`).mt(10).w_full().overflow_x_scroll().child(v_flex().w_full().min_w(first + used.reduce((sum, i) => sum + widths[i] + 2, 0)).gap(2).child(head)
      .children(rows.map(item => h_flex().w_full().gap(2).child(div().w(first).flex_none().py(4).pr(8).truncate().child(name(item.key))).children(used.map(i => cell(item, i)))))),
      ...(hidden.length ? [this.quiet(`${hidden.join(" and ")} in the table`)] : [])];
  }

  table(chart, found) {
    return this.sheet(chart, found, () => this.namedRows(found));
  }

  namedRows(found) {
    const { shaped } = found;
    const list = shaped.by === "day" ? [...shaped.list].reverse() : shaped.list;
    const heads = [NAMES[shaped.by] ?? shaped.by, ...shaped.names.map(({ label }) => label), shaped.valueName];
    return { heads, rows: list.map(item => [nameOf(found, item.key), ...[...item.parts, item.value].map(value => printed(shaped, value))]) };
  }

  raw(chart, found) {
    return this.sheet(chart, found, () => this.rawRows(found));
  }

  rawRows({ shaped, names }) {
    const cell = (value, i) => {
      if (value === null) return "";
      if (typeof value === "number") return exact(value);
      const column = shaped.columns[i];
      return names.get(column)?.long(value) ?? word(column, value);
    };
    return { heads: shaped.columns.map(column => NAMES[column] ?? column), rows: shaped.rows.map(row => row.map(cell)) };
  }

  // The texts of a table, which can have 2,000 rows, are made once for each answer and not in each draw.
  textsOf({ shaped }, read) {
    if (!this.sheets.has(shaped)) {
      const { heads, rows } = read();
      this.sheets.set(shaped, { heads, rows, widths: heads.map((head, i) => widthOf([head, ...rows.map(row => row[i])])) });
    }
    return this.sheets.get(shaped);
  }

  // The head is a row of its own, above the rows that scroll, so both take the widths from the text.
  sheet(chart, found, read) {
    const { t } = this;
    const { heads, rows, widths } = this.textsOf(found, read);
    const line = cells => h_flex().w_full().h(ROW_HEIGHT).items_center().children(cells.map((text, i) => {
      const cell = div().px(8).flex_grow(widths[i]).flex_basis(widths[i]).truncate().child(text);
      return i ? cell.flex_shrink(0).text_right() : cell.pl(0).flex_shrink(1).min_w(Math.min(widths[0], 160));
    }));
    const height = Math.min(rows.length * ROW_HEIGHT, TABLE_HEIGHT - ROW_HEIGHT);
    const least = Math.min(widths[0], 160) + widths.slice(1).reduce((sum, width) => sum + width, 0);
    return [div().id(`table-${chart.id}`).role("table").mt(10).w_full().overflow_x_scroll().child(v_flex().w_full().min_w(least)
      .child(line(heads).text_size(14).font_medium().text_color(t.muted))
      .child(v_virtual_list(`table-rows-${chart.id}`, rows.length, ROW_HEIGHT, i => String(i),
        ({ start, end }) => rows.slice(start, end).map(row => line(row).border_t_1().border_color(t.border))).w_full().h(height)))];
  }
}

const widthOf = texts => Math.min(WIDEST, Math.max(56, Math.ceil(texts.reduce((most, text) => Math.max(most, text.length), 0) * LETTER) + 16));

function linePath(values, top) {
  const path = PathBuilder.stroke(2);
  const x = i => 100 * (i + 0.5) / values.length;
  const y = value => 100 - 100 * value / top;
  // A single value is a short level line.
  const points = values.length > 1 ? values.map((value, i) => [x(i), y(value)]) : [[x(0) - 1, y(values[0])], [x(0) + 1, y(values[0])]];
  points.forEach(([x, y], i) => i ? path.line_to(`${x}%`, `${y}%`) : path.move_to(`${x}%`, `${y}%`));
  return path.build();
}
