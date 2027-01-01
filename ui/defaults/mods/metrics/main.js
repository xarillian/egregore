// The Metrics page: dashboards of charts, each a query on the tables that the daemon publishes.
import { View, div } from "gpui-kit";
import { Input, InputState, ScrollHandle, h_flex, v_flex } from "gpui-base";
import { checking, focused, nextCommand, notify, panes, settings, theme, window } from "herdr";
import { daemon, setFloatClearance } from "egregore";
import { Charts, marksOf } from "./charts.js";
import { colorsOn } from "./colors.js";
import { Controls } from "./controls.js";
import { Dashboards, MOD, newChart } from "./dashboards.js";
import { Divider } from "./divider.js";
import { EDITOR_SHARE, EDITOR_WIDTH, Editor } from "./editor.js";
import { dayLabel, word } from "./labels.js";
import { Queries, reasonOf } from "./queries.js";
import { isSame, result } from "./result.js";
import { dayOf, sinceOf } from "./shape.js";
import { FIRST_TOKENS, PROJECTS, isOwn, readsTokens } from "./sql.js";
import { UndoBar } from "./undobar.js";

const RANGES = [[7, "7 days"], [30, "30 days"], [0, "All time"]];
const FIRST = "metrics/usage.json";
// The page is too narrow for two charts, or for the editor beside them, below this width.
const NARROW = 1000;
const TICK = 2000;
const REFRESH = 5 * 60_000;

export default class Metrics extends View {
  init(_props, cx) {
    this.dashboards = new Dashboards();
    this.queries = new Queries();
    this.controls = new Controls(this);
    this.charts = new Charts(this);
    this.undoBar = new UndoBar(this);
    this.key = localStorage.getItem("dashboard") ?? FIRST;
    this.range = Number(localStorage.getItem("range") ?? 30);
    this.project = localStorage.getItem("project") || null;
    // What each chart shows, by its id.
    this.shown = new Map();
    this.asTable = new Set();
    this.handles = new Map();
    this.editor = null;
    this.naming = null;
    this.hovered = null;
    this.focused = null;
    this.isRead = false;
    // Why the files are not watched, and why the last read of them failed.
    this.unwatched = null;
    this.unread = null;
    this.width = 1280;
    this.height = 800;
    this.editorDivider = new Divider("editor", "right", { least: 280, rest: 420 });
    this.lowEditorDivider = new Divider("low-editor", "bottom", { rest: 240 });
    // Where the page starts in the window, once a press has told it.
    this.left = null;
    this.t = theme();
    this.today = dayOf(Date.now());
    this.handle = cx.focus_handle();
    this.menuFocus = cx.focus_handle();
    this.plusFocus = cx.focus_handle();
    this.menuScroll = ScrollHandle.new();
    this.scroll = ScrollHandle.new();
    if (checking()) return;
    this.refreshedAt = Date.now();
    this.wasShown = true;
    cx.spawn(cx => this.readFiles(cx));
    cx.spawn(cx => this.followTime(cx));
    cx.spawn(async cx => {
      for (;;) {
        if (await nextCommand() === "focus") this.handle.focus();
        cx.notify();
      }
    });
  }

  close() {
    this.dashboards.close();
  }

  // The files and the time --------------------------------------------------------

  async readFiles(cx) {
    const { unwatched } = this;
    // Watch first, so that no change is missed between the read and the watch.
    this.unwatched = await this.dashboards.watch(cx, cx => this.reread(cx)).then(() => null, reasonOf);
    if (unwatched !== this.unwatched) cx.notify();
    await this.reread(cx);
  }

  async reread(cx) {
    const { unread } = this;
    const isChanged = await this.readAgain();
    if (!isChanged && this.isRead && unread === this.unread) return;
    this.isRead = true;
    this.change(cx);
  }

  // Reads every file again, and returns whether something in them changed.
  async readAgain() {
    try {
      const isChanged = await this.dashboards.read();
      this.unread = null;
      return isChanged;
    } catch (error) {
      this.unread = reasonOf(error);
      return false;
    }
  }

  async followTime(cx) {
    for (;;) {
      await cx.sleep(TICK);
      this.tick(cx, Date.now());
    }
  }

  // Asks again for what time, the daemon, or a mod can have changed since the page was last on screen.
  tick(cx, now) {
    const isShown = this.isShown();
    if (isShown && !this.wasShown) cx.spawn(cx => this.readFiles(cx));
    this.wasShown = isShown;
    if (!isShown) return;
    const { running } = daemon();
    const isBack = running && this.wasRunning === false && this.queries.hasErrors;
    this.wasRunning = running;
    const today = dayOf(now);
    const isDue = now - this.refreshedAt >= REFRESH;
    if (!isBack && !isDue && today === this.today) return;
    this.today = today;
    if (isBack || isDue) {
      this.queries.refresh();
      this.refreshedAt = now;
    }
    this.change(cx);
  }

  isShown() {
    if (!window()?.visible) return false;
    const tab = focused()?.tab;
    return panes().some(pane => pane.mod === MOD && pane.tab === tab);
  }

  // What the page shows -----------------------------------------------------------

  get dashboard() {
    const { list } = this.dashboards;
    return list.find(({ key }) => key === this.key) ?? list[0] ?? null;
  }

  // The charts of the dashboard, with the draft in place of the one it changes.
  get drawn() {
    const charts = this.dashboard?.charts ?? [];
    const draft = this.editor?.chart;
    if (!draft || this.editor.dashboard !== this.dashboard?.key) return charts;
    return charts.some(({ id }) => id === draft.id) ? charts.map(chart => chart.id === draft.id ? draft : chart) : [...charts, draft];
  }

  get filters() {
    return { since: sinceOf(this.range, this.today), project: this.project, today: this.today, projectName: this.project && word("project", this.project) };
  }

  // Runs what the person or a file changed, then asks for what the charts now need.
  change(cx, act = () => {}) {
    act();
    this.update();
    this.syncMarks(cx);
    this.clearFloats();
    cx.notify();
    cx.spawn(cx => this.queries.run(() => {
      if (!this.update()) return;
      this.syncMarks(cx);
      cx.notify();
    }));
  }

  // Takes the answers that are there, and sets which are still to ask. Returns whether something on screen changed.
  update() {
    const answer = sql => this.queries.get({ sql });
    const before = [this.firstTokens, this.projects];
    this.checkEditor();
    [this.firstTokens, this.projects] = [answer(FIRST_TOKENS), answer(PROJECTS)];
    const isChanged = before[0] !== this.firstTokens || before[1] !== this.projects;
    const needs = [];
    const changed = this.drawn.filter(chart => this.updateChart(chart, needs));
    const kept = new Set(this.drawn.map(({ id }) => id));
    for (const id of this.shown.keys()) if (!kept.has(id)) this.shown.delete(id);
    this.queries.want([...needs, { sql: FIRST_TOKENS }, { sql: PROJECTS }]);
    this.reveal();
    return isChanged || changed.length > 0;
  }

  // Notices when another program took the chart of the editor out of its dashboard, where a save would add it again.
  checkEditor() {
    const { editor } = this;
    if (!editor || editor.isLost) return;
    const dashboard = this.dashboards.list.find(({ key }) => key === editor.dashboard);
    editor.isLost = !dashboard || !(editor.isNew || dashboard.charts.some(({ id }) => id === editor.chart.id));
  }

  // Scrolls to the chart that the editor opened, again until its answer is there, because the chart grows with it.
  reveal() {
    const id = this.unrevealed;
    if (!id) return;
    const row = this.grouped().findIndex(charts => charts.some(chart => chart.id === id));
    if (row >= 0) this.scroll.scroll_to_item(this.notes.length + row);
    if (row < 0 || this.shown.has(id)) this.unrevealed = null;
  }

  // Takes what `chart` now shows, and adds the queries for it to `needs`. Returns whether it shows something else.
  updateChart(chart, needs) {
    const isDraft = chart.id === this.editor?.chart.id;
    if (isDraft && this.editor.isTyping) return false;
    const { filters } = this;
    const filterKey = JSON.stringify(filters);
    const lookUp = query => this.queries.get(query);
    const isRaw = this.asTable.has(chart.id) && isOwn(chart) && chart.type !== "number";
    const real = result(chart, filters, lookUp);
    // A query that its own chart type cannot draw is an error in the table too, or it could be saved.
    const found = isRaw && !real.error ? result({ ...chart, type: "table" }, filters, lookUp) : real;
    needs.push(...found.needs);
    const isEdited = isDraft && this.editor.follow(found);
    if (!found.isReady) return isEdited;
    const before = this.shown.get(chart.id);
    const isKnown = before?.chart === chart && before.isRaw === isRaw && before.filterKey === filterKey && isSame(before.found, found);
    // A wrong query leaves the last good chart in place while it is edited.
    const isKept = isDraft && found.error !== null && Boolean(before) && before.found.error === null;
    if (isKnown || isKept) return isEdited;
    this.shown.set(chart.id, { chart, isRaw, filterKey, found });
    return true;
  }

  // Makes a focus handle for each mark on screen, which a draw may not do itself.
  syncMarks(cx) {
    const marks = new Set([...this.shown.values()].flatMap(({ chart, found }) => marksOf(found, chart)));
    for (const [id, handle] of this.handles) {
      if (marks.has(id)) continue;
      handle.release();
      this.handles.delete(id);
    }
    for (const id of marks) if (!this.handles.has(id)) this.handles.set(id, cx.focus_handle());
    if (!marks.has(this.hovered)) this.hovered = null;
  }

  hover(id, isOn, cx) {
    if (isOn === (this.hovered === id)) return;
    this.hovered = isOn ? id : null;
    cx.notify();
  }

  get markShown() {
    return this.hovered ?? this.focused;
  }

  // What the person does -----------------------------------------------------------

  keep(name, value) {
    localStorage.setItem(name, String(value));
  }

  // Runs a change of what the page shows, which closes the name form and asks again for what failed.
  go(cx, act) {
    this.closeNaming();
    this.queries.retry();
    this.change(cx, act);
  }

  open(key) {
    this.dropEditor();
    this.key = key;
    this.keep("dashboard", key);
    this.scroll.scroll_to_item(0);
  }

  setRange(range) {
    this.range = range;
    this.keep("range", range);
  }

  setProject(project) {
    this.project = project || null;
    this.keep("project", project);
  }

  toggleTable(id) {
    if (!this.asTable.delete(id)) this.asTable.add(id);
  }

  edit(chart, isNew) {
    const isOpen = this.editor?.chart.id === chart.id;
    this.dropEditor();
    if (isOpen) return;
    this.editor = new Editor(this, chart, { isNew });
    this.unrevealed = chart.id;
  }

  dropEditor() {
    this.editor?.close();
    this.editor = null;
  }

  closeEditor(cx) {
    this.go(cx, () => { this.dropEditor(); this.handle.focus(); });
  }

  save(cx) {
    const { editor, dashboard } = this;
    if (!editor.isReady) return;
    editor.isSaving = true;
    const text = `${editor.isNew ? "Added" : "Saved"} ${editor.chart.title || "Untitled"}`;
    this.write(cx, text, () => this.dashboards.save(dashboard, this.drawn), reason => {
      editor.isSaving = false;
      editor.refused = reason;
    });
    cx.notify();
  }

  removeChart(cx) {
    const { editor, dashboard } = this;
    const { id, title } = dashboard.charts.find(({ id }) => id === editor.chart.id) ?? editor.chart;
    this.write(cx, `Removed ${title || "Untitled"}`, () => this.dashboards.save(dashboard, dashboard.charts.filter(chart => chart.id !== id)), reason => { editor.refused = reason; });
  }

  // Deletes the file of a person's own dashboard, or their copy of a mod's, which then shows again.
  removeDashboard(cx) {
    const { dashboard } = this;
    this.write(cx, `${dashboard.hasOriginal ? "Restored" : "Removed"} ${dashboard.name}`, () => this.dashboards.remove(dashboard));
  }

  addDashboard(cx) {
    const name = this.naming?.value().trim();
    if (!name) return;
    this.closeNaming();
    this.write(cx, `Added ${name}`, async () => {
      const { change, key } = await this.dashboards.add(name);
      this.open(key);
      return change;
    });
  }

  // Runs `write`, which returns the change of a file, and offers to undo it as `text`. A refusal goes to `refused`.
  write(cx, text, write, refused = reason => notify({ title: "Could not change the dashboard", body: reason, level: "error" })) {
    const { key, editor } = this;
    cx.spawn(async cx => {
      try {
        const change = await write();
        // Read before the editor closes, because the next change is made to what the list holds.
        await this.readAgain();
        // The person can have opened another chart by now.
        if (this.editor === editor) this.dropEditor();
        this.undoBar.show(text, cx => this.undo(change, key, cx), cx);
      } catch (error) {
        refused(reasonOf(error));
        await this.readAgain();
      }
      this.change(cx);
    });
  }

  undo(change, key, cx) {
    cx.spawn(async cx => {
      try {
        await this.dashboards.undo(change);
        // Back to the dashboard that was open before the change.
        if (this.key !== key) this.open(key);
      } catch (error) {
        notify({ title: "Could not undo", body: reasonOf(error), level: "error" });
      }
      await this.readAgain();
      // The editor can hold the chart that the undone change was made to.
      this.checkEditor();
      if (this.editor?.isLost) this.dropEditor();
      this.change(cx);
    });
  }

  toggleNaming(cx) {
    if (this.naming) return this.go(cx);
    this.naming = InputState.new({ placeholder: "Name" });
    this.naming.on("change", (_event, cx) => cx.notify());
    this.naming.on("submit", (_event, cx) => this.addDashboard(cx));
    this.naming.focus();
    cx.notify();
  }

  closeNaming() {
    this.naming?.release();
    this.naming = null;
  }

  // Drawing -----------------------------------------------------------------------

  get isNarrow() {
    return this.width < NARROW;
  }

  // The widest part of the page around the middle of the window, or the whole page when that part is narrower than `least`.
  middle(least) {
    const zoom = settings().zoom || 1;
    const at = this.left === null ? 0 : globalThis.window.viewport_size().width / zoom / 2 - this.left;
    const half = Math.min(at, this.width - at);
    return 2 * half < least ? { left: 0, width: this.width } : { left: at - half, width: 2 * half };
  }

  // The width of the editor beside the charts, or its height below them.
  get editorLength() {
    return this.isNarrow ? this.lowEditorDivider.size(EDITOR_SHARE * this.height, this.height) : this.editorDivider.size(EDITOR_WIDTH, this.width);
  }

  // Keeps the window's own undo bar over the charts, and above the bar of this page.
  clearFloats() {
    const isOpen = this.editor !== null;
    const right = isOpen && !this.isNarrow ? this.editorLength : 0;
    const bottom = Math.max(isOpen && this.isNarrow ? this.editorLength : 0, this.undoBar.clearance);
    const next = JSON.stringify([right, bottom]);
    if (next === this.cleared) return;
    this.cleared = next;
    setFloatClearance(right || bottom ? { right, bottom } : null);
  }

  tabs() {
    const { t, controls, dashboard } = this;
    const tab = ({ key, name }) => {
      const isOn = key === dashboard?.key;
      return controls.press(`dashboard-${key}`, cx => this.go(cx, () => this.open(key))).role("tab").aria_selected(isOn).px(12).py(6).text_size(16)
        .when(isOn, el => el.bg(t.solid).text_color(t.solid_foreground)).when(!isOn, el => el.hover(s => s.bg(t.selection))).child(name);
    };
    // An element with a role and no id gets another identity when the charts change, and its buttons then lose a click.
    return h_flex().id("metrics-dashboards").role("tab_list").flex_wrap().items_center().gap(2).children(this.dashboards.list.map(tab))
      .child(controls.iconButton("add-dashboard", "plus", "Add a dashboard", cx => this.toggleNaming(cx)).track_focus(this.plusFocus));
  }

  nameForm() {
    const { t, controls, naming } = this;
    if (!naming) return [];
    return [h_flex().id("dashboard-name-form").gap(4)
      .on_key_down((event, cx) => {
        if (event.key !== "escape") return;
        cx.stop_propagation();
        this.closeNaming();
        this.plusFocus.focus();
        cx.notify();
      })
      .child(div().id("dashboard-name").w(170).px(10).py(5).bg(t.raised).cursor_text().child(Input.new(naming).w_full()))
      .child(controls.main("dashboard-name-add", "Add", cx => this.addDashboard(cx), { isOff: !naming.value().trim() }))
      .child(controls.button("dashboard-name-cancel", "Cancel", cx => this.go(cx)))];
  }

  // The projects of the published tables, with "Other" last.
  projectOptions() {
    const found = new Set((this.projects?.rows ?? []).map(([project]) => project).filter(project => project !== null));
    if (this.project) found.add(this.project);
    const named = [...found].filter(project => project !== "other").sort((a, b) => a.localeCompare(b));
    return [["", "All projects"], ...[...named, ...(found.has("other") ? ["other"] : [])].map(project => [project, word("project", project)])];
  }

  header() {
    const { t, controls, dashboard } = this;
    const canAdd = Boolean(dashboard) && !dashboard.error;
    return h_flex().id("metrics-header").flex_none().w_full().flex_wrap().items_center().gap(8).px(20).py(12).border_b_2().border_color(t.foreground)
      .child(this.tabs()).children(this.nameForm()).child(div().flex_1())
      .child(h_flex().id("metrics-range").role("group").accessibility_label("Time").gap(2).children(RANGES.map(([range, label]) =>
        controls.choice(`range-${range}`, label, this.range === range, cx => this.go(cx, () => this.setRange(range))))))
      .child(controls.select("metrics-project", "Project", this.projectOptions(), this.project ?? "", (project, cx) => this.go(cx, () => this.setProject(project))))
      .child(controls.button("add-chart", "Add chart", cx => this.go(cx, () => this.edit(newChart(), true)), { isOff: !canAdd }));
  }

  chart(chart) {
    const { t, controls } = this;
    const isOn = this.editor?.chart.id === chart.id;
    const shown = this.shown.get(chart.id);
    const isTable = this.asTable.has(chart.id);
    return v_flex().id(chart.id).role("article").relative().flex_1().flex_basis(0).min_w(0).pt(16).pb(22).border_b_1().border_color(t.border)
      .when(isOn, el => el.child(div().absolute().top(0).left(0).right(0).h(3).bg(t.ring)))
      .child(h_flex().w_full().items_center().gap(8).child(div().flex_1().min_w(0).text_size(18).line_height(1.25).font_semibold().child(chart.title || "Untitled"))
        .when(chart.type !== "number" && chart.type !== "table", el => el.child(controls.iconButton(`as-table-${chart.id}`, "table", "Show as a table",
          cx => this.go(cx, () => this.toggleTable(chart.id)), { isOn: isTable })))
        .child(controls.iconButton(`edit-${chart.id}`, "edit", "Edit chart", cx => this.go(cx, () => this.edit(chart, false)))))
      .children(shown ? this.body(shown, isTable) : [div().h(60)]);
  }

  body({ chart, found }, isTable) {
    const { t } = this;
    if (found.error) return [div().id(`error-${chart.id}`).py(22).text_color(t.red_text).child(this.editor?.chart.id === chart.id ? "The query has an error." : found.error)];
    if (found.reason) return [div().id(`missing-${chart.id}`).py(22).text_color(t.muted).child(found.reason)];
    return this.charts.draw(chart, found, isTable ? "table" : chart.type);
  }

  // The charts of each row: a wide one has its own, and the others share one in pairs.
  grouped() {
    const rows = [];
    for (const chart of this.drawn) {
      const last = rows.at(-1);
      if (this.isNarrow || chart.wide || !last || last.length > 1 || last[0].wide) rows.push([chart]);
      else last.push(chart);
    }
    return rows;
  }

  rows() {
    return this.grouped().map(row => h_flex().w_full().items_stretch().gap(36).children(row.map(chart => this.chart(chart)))
      .when(row.length === 1 && !row[0].wide && !this.isNarrow, el => el.child(div().flex_1().flex_basis(0))));
  }

  // Whether a chart reads the days before the first tokens were recorded.
  get readsUnrecorded() {
    const day = this.firstTokens?.rows?.[0]?.[0];
    const { since } = this.filters;
    return Boolean(day) && !(since && since >= day) && this.drawn.some(readsTokens);
  }

  // The lines above the charts.
  get notes() {
    return [
      ...[this.unwatched, this.unread].filter(Boolean).map(text => ({ text, isFailure: true })),
      ...(this.readsUnrecorded ? [{ text: `Tokens are recorded since ${dayLabel(this.firstTokens.rows[0][0])}.` }] : []),
    ];
  }

  main() {
    const { t, dashboard, controls } = this;
    const line = text => div().py(16).text_color(t.muted).child(text);
    const notes = this.notes.map(({ text, isFailure }) => isFailure ? line(text).text_color(t.red_text) : line(text).pb(0).text_size(14));
    if (!dashboard) return this.isRead ? [...notes, line("There are no dashboards.")] : [];
    const last = dashboard.isShipped || dashboard.text === null ? [] : [div().py(16).flex().child(controls.button("remove-dashboard", dashboard.hasOriginal ? "Restore the original" : "Remove dashboard",
      cx => { this.closeNaming(); this.removeDashboard(cx); }))];
    if (dashboard.error) return [...notes, div().id("dashboard-error").py(16).text_color(t.red_text).child(`${dashboard.path} can't be read. ${dashboard.error}`), ...last];
    return [...notes, ...(this.drawn.length ? this.rows() : [line("This dashboard has no charts.")]), ...last];
  }

  resize({ width, height }, cx) {
    const zoom = settings().zoom || 1;
    this.width = width / zoom;
    this.height = height / zoom;
    this.clearFloats();
    cx.notify();
  }

  // The style of the focus shows only while the person moves with the keyboard.
  setByKeyboard(isOn, cx) {
    if (this.byKeyboard === isOn && !isOn) return;
    this.byKeyboard = isOn;
    cx.notify();
  }

  render(cx) {
    this.t = theme();
    const { t, editor } = this;
    this.colors = colorsOn(t.background);
    this.focused = this.byKeyboard ? [...this.handles].find(([, handle]) => handle.is_focused())?.[0] ?? null : null;
    const charts = v_flex().relative().flex_1().min_w(0).min_h(0).h_full()
      .child(v_flex().id("metrics-charts").size_full().overflow_y_scroll().track_scroll(this.scroll).px(20).pt(4).pb(60).children(this.main()));
    const isBeside = !this.isNarrow;
    const divider = isBeside ? this.editorDivider : this.lowEditorDivider;
    // A drag of the divider only draws again.
    this.clearFloats();
    return v_flex().id("metrics").relative().size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4).track_focus(this.handle)
      // The window moves the focus at the press of Tab and does not pass it on, so only its release comes here.
      .on_key_up((event, cx) => { if (event.key === "tab") this.setByKeyboard(true, cx); })
      .on_mouse_down("left", ({ bounds }, cx) => {
        if (bounds) this.left = bounds.x / (settings().zoom || 1);
        this.setByKeyboard(false, cx);
      })
      .on_size_change((size, cx) => this.resize(size, cx))
      .child(this.header())
      .child((isBeside ? h_flex() : v_flex()).flex_1().min_h(0).w_full().relative().items_stretch().child(charts)
        .children(editor ? [editor.draw({ isBeside, length: this.editorLength }), divider.draw()] : []))
      .children(this.undoBar.draw(cx));
  }
}
