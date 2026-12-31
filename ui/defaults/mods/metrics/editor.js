// The editor of one chart. It changes a draft, and only Save writes it.
import { div } from "gpui-kit";
import { Input, InputState, Textarea, TextareaState, h_flex, v_flex } from "gpui-base";
import { icon, mono } from "./controls.js";
import { SHAPE } from "./shape.js";
import { FIRST_QUERY, NAMES, PUBLISHED, TABLES, TYPES, canSplit, isOwn, settle, sqlOf, textOf } from "./sql.js";

// How long the text of a query must stay the same before it is asked.
const TYPING_PAUSE = 400;
// The width of the editor beside the charts, and its share of the height below them.
export const EDITOR_WIDTH = 380;
export const EDITOR_SHARE = 0.46;

const LOST = "Another program changed or removed this chart. Copy what you need, then select Cancel.";
const GIVEN = ":since and :project come from the time and project at the top.";

export class Editor {
  // Opens in an event handler or a task, because the text boxes are made here. `chart` becomes the draft.
  constructor(page, chart, { isNew }) {
    this.page = page;
    // The key of the dashboard that the chart belongs to.
    this.dashboard = page.dashboard.key;
    this.chart = { ...chart };
    this.isNew = isNew;
    // The choices of the menus, which stay while the person writes SQL.
    this.menus = isOwn(chart) ? settle(FIRST_QUERY, chart.type) : chart.query;
    // Why the draft cannot be drawn, and why the last save failed.
    this.error = null;
    this.refused = null;
    this.isLost = false;
    this.isAnswered = false;
    this.isTyping = false;
    this.isSaving = false;
    this.showsTables = false;
    this.pauses = 0;
    this.title = InputState.new({ value: chart.title });
    this.sql = TextareaState.new({ value: textOf(chart), rows: 8 });
    this.sql.set_auto_grow(8, 40);
    this.title.on("change", (_event, cx) => this.retitle(this.title.value(), cx));
    this.sql.on("change", (_event, cx) => this.type(this.sql.value(), cx));
    this.title.focus();
  }

  close() {
    this.isClosed = true;
    this.title.release();
    this.sql.release();
  }

  retitle(title, cx) {
    if (title === this.chart.title) return;
    this.chart = { ...this.chart, title };
    cx.notify();
  }

  // Takes the text of the query. SQL that the menus would write stays a query of the menus.
  type(text, cx) {
    if (text === textOf(this.chart)) return;
    this.chart = { ...this.chart, query: text === sqlOf(this.menus) ? this.menus : text };
    this.isTyping = true;
    this.refused = null;
    const pause = ++this.pauses;
    cx.notify();
    cx.spawn(async cx => {
      await cx.sleep(TYPING_PAUSE);
      if (pause !== this.pauses || this.isClosed) return;
      this.isTyping = false;
      this.page.change(cx);
    });
  }

  // Takes whether the draft can be drawn. Returns whether that changed.
  follow({ error, uses }) {
    const isAnswered = uses[0] !== null;
    if (error === this.error && isAnswered === this.isAnswered) return false;
    this.error = error;
    this.isAnswered = isAnswered;
    return true;
  }

  // Changes the draft with a choice, and writes the query of the menus into the text box.
  choose(more, cx) {
    this.chart = { ...this.chart, ...more };
    this.refused = null;
    if (!isOwn(this.chart)) {
      this.menus = settle(this.chart.query, this.chart.type);
      this.chart.query = this.menus;
      this.isTyping = false;
      this.pauses++;
      if (this.sql.value() !== sqlOf(this.menus)) this.sql.set_value(sqlOf(this.menus));
    }
    this.page.queries.retry();
    this.page.change(cx);
  }

  // Whether the draft can be saved: its query has an answer that the chart type can draw.
  get isReady() {
    return !this.isLost && !this.isTyping && !this.isSaving && !this.error && this.isAnswered;
  }

  draw({ isBeside }) {
    const { page, chart } = this;
    const { t } = page;
    const isMenus = !isOwn(chart);
    const el = v_flex().id("metrics-editor").role("complementary").accessibility_label("Edit chart").flex_none().p(16).gap(12).overflow_y_scroll();
    return (isBeside ? el.w(EDITOR_WIDTH).h_full().border_l_2() : el.w_full().h(`${100 * EDITOR_SHARE}%`).border_t_2()).border_color(t.foreground)
      .child(page.controls.field("Title", this.box("metrics-title", Input.new(this.title).w_full())))
      .child(this.types())
      .children(isMenus ? this.choices() : [])
      .child(page.controls.check("metrics-wide", "Full width", chart.wide, cx => this.choose({ wide: !this.chart.wide }, cx)))
      .child(this.query(isMenus))
      .child(div().text_size(14).text_color(t.muted).flex().flex_wrap().gap_x(4)
        // Each word wraps by itself, because the names of the parameters have another font.
        .children(GIVEN.split(" ").map(word => word.startsWith(":") ? div().font_family(mono()).text_size(13).child(word) : word)))
      .child(this.tables())
      .child(this.actions());
  }

  box(id, input) {
    const { t } = this.page;
    return div().id(id).w_full().px(10).py(7).bg(t.raised).text_color(t.foreground).cursor_text().child(input);
  }

  types() {
    const { controls } = this.page;
    const all = Object.entries(TYPES).map(([type, name]) => controls.choice(`metrics-type-${type}`, name, this.chart.type === type, cx => this.choose({ type }, cx)).flex_1().flex_basis(0));
    return v_flex().w_full().gap(2).child(h_flex().w_full().gap(2).children(all.slice(0, 3))).child(h_flex().w_full().gap(2).children(all.slice(3)));
  }

  choices() {
    const { controls } = this.page;
    const { query, type } = this.chart;
    const { by, measures } = TABLES[query.table];
    const put = key => (value, cx) => this.choose({ query: { ...query, [key]: value || undefined } }, cx);
    const menu = (key, label, options, value = query[key]) => controls.field(label, controls.select(`metrics-${key}`, label, options, value, put(key)).w_full());
    const named = columns => columns.map(column => [column, NAMES[column]]);
    return [
      menu("table", "Data", Object.entries(TABLES).map(([table, { name }]) => [table, name])),
      ...(Object.keys(measures).length > 1 ? [menu("measure", "Measure", Object.entries(measures).map(([measure, { name }]) => [measure, name]))] : []),
      ...(type === "number" ? [] : [menu("by", "For each", named(by)), menu("split", "Split by", [["", "Nothing"], ...named(canSplit(query.table, query.by))], query.split ?? "")]),
    ];
  }

  query(isMenus) {
    const { page, chart } = this;
    const { t, controls } = page;
    const said = this.isLost ? LOST : this.refused ?? this.error;
    return v_flex().w_full().gap(8)
      .child(h_flex().w_full().items_center().child(div().flex_1().text_size(14).text_color(t.muted).child("Query"))
        .when(!isMenus, el => el.child(controls.button("metrics-use-menus", "Use the menus", cx => this.choose({ query: this.menus }, cx)))))
      .child(this.box("metrics-sql", Textarea.new(this.sql).w_full().min_h(150).font_family(mono()).text_size(13).line_height(1.5)))
      .when(Boolean(said), el => el.child(div().id("metrics-error").role("alert").text_size(14).text_color(t.red_text).child(said ?? "")))
      .when(!isMenus, el => el.child(div().text_size(14).text_color(t.muted).child(SHAPE[chart.type])));
  }

  tables() {
    const { t, controls } = this.page;
    return v_flex().w_full().gap(8)
      .child(controls.press("metrics-tables", cx => { this.showsTables = !this.showsTables; cx.notify(); }).flex().items_center().gap(6).aria_selected(this.showsTables)
        .child(icon(this.showsTables ? "down" : "right", 12)).child("Tables"))
      .when(this.showsTables, el => el.children(Object.entries(PUBLISHED).map(([table, columns]) => v_flex()
        .child(div().font_family(mono()).text_size(13).font_semibold().child(table)).child(div().text_size(14).text_color(t.muted).child(columns.join(", "))))));
  }

  actions() {
    const { page, isNew } = this;
    const { controls } = page;
    return controls.buttons([
      controls.main("metrics-save", "Save", cx => page.save(cx), { isOff: !this.isReady }),
      controls.button("metrics-cancel", "Cancel", cx => page.closeEditor(cx)),
      ...(isNew || this.isLost ? [] : [div().flex_1(), controls.button("metrics-remove", "Remove", cx => page.removeChart(cx))]),
    ]);
  }
}
