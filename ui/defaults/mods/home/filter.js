// The Filter panel over the queue: the `[queue]` table of one project, which says which issues egregore takes. Each change
// is saved at once.
import { div } from "gpui-kit";
import { h_flex, Input, v_flex } from "gpui-base";
import { bringBackRemoved, previewConfig, saveConfig } from "egregore";
import { icon, mark } from "./controls.js";
import { drafting } from "./drafting.js";
import { pressable } from "./item.js";
import { Matches } from "./matches.js";
import { flag, iconButton } from "./menus.js";
import {
  assignees, everything, exampleOf, flipped, hasFilter, labelsLeft, leftToAdd, people, shownRows, withAssignee, withKey,
} from "./conditions.js";
import { Removed } from "./removed.js";
import { issuePriorities, tracker } from "./settings.js";

const QUEUE = ["queue"];
const PENDING = 0.5;
// The share of the page that the panel may take before it scrolls, so that the queue stays in view.
const MOST = 0.48;

export class FilterPanel extends drafting(Object) {
  // `page` is the Home page, which gives the panel its keyboard handle and its menu.
  constructor(page, cx) {
    super();
    this.page = page;
    this.handle = page.handle;
    this.project = null;
    // The condition that was added last. Its row shows before it has a value.
    this.added = null;
    // The conditions that Everything took the place of, for when it is turned off again.
    this.before = {};
    this.matches = new Matches();
    this.removed = new Removed();
    // The table that each project gets, from its first change until everything is saved.
    this.chosen = new Map();
    // Why the last change was not saved.
    this.refusal = null;
    this.startDrafting(cx);
  }

  get height() {
    return this.page.height;
  }

  get isOpen() {
    return this.page.panel === "filter";
  }

  // ---------- The filter ----------

  get projects() {
    return this.v.places().map(({ project }) => project).filter((project) => project !== null);
  }

  // Why no projects are known. A machine config that does not load still lists them, as long as it is TOML.
  get unlisted() {
    if (this.v.error || this.projects.length) return this.v.error;
    return this.v.livePlace(null)?.error ?? null;
  }

  get queue() {
    return this.v.table(this.project, QUEUE);
  }

  get saved() {
    return this.v.tableInFile(this.project, QUEUE);
  }

  put(queue) {
    this.chosen.set(this.project, queue);
    this.v.setTable(this.project, QUEUE, queue);
  }

  set(key, value) {
    this.put(withKey(this.queue, key, value));
  }

  flip(key, item) {
    this.set(key, flipped(this.queue[key] ?? [], item, this.saved[key]));
  }

  // Takes a typed item once: typing it again does not take it out.
  add(key, item) {
    if (!(this.queue[key] ?? []).includes(item)) this.flip(key, item);
  }

  flipAssignee(id) {
    this.put(withAssignee(this.queue, flipped(assignees(this.queue), id, this.saved.assignee), this.saved));
  }

  flipEverything() {
    const { queue } = this;
    const isOn = !queue.unfiltered;
    if (isOn) this.before = queue;
    this.put(everything(queue, isOn, this.before));
  }

  show(project) {
    if (project === this.project) return;
    // A refused choice must not hold back those for another project.
    if (this.refusal) this.v.discard();
    this.refusal = null;
    this.project = project;
    this.added = null;
    this.before = {};
  }

  // ---------- Saving ----------

  changed(cx) {
    this.save(cx);
    cx.notify();
  }

  recheck(cx) {
    this.save(cx);
  }

  // Writes the draft to the project's file. One write runs at a time, and it goes on until nothing is left to write.
  save(cx) {
    if (this.isSaving) return;
    this.isSaving = true;
    cx.spawn(async cx => {
      this.refusal = null;
      while (this.v.draft.size && !this.refusal) {
        this.refusal = await this.write();
        cx.notify();
      }
      this.chosen.clear();
      this.isSaving = false;
      cx.notify();
    });
  }

  // Returns why egregore does not take the draft, or null. A refused draft stays in the panel, so that it can be corrected.
  async write() {
    const { v } = this;
    const { version } = v;
    const sent = new Map(v.draft);
    try {
      v.show(await previewConfig(v.changes()), version);
      if (version !== v.version) return null;
      if ([...sent.keys()].some(id => v.overtaken(id))) {
        v.discard();
        return "The settings file changed at the same time, so your last choice was not saved. Choose it again.";
      }
      const refused = v.refusals()[0]?.reason;
      if (refused) return refused;
      const { places } = await saveConfig(v.changes(), v.seen());
      const isChanged = version !== v.version;
      v.load({ places, error: null });
      v.settle(sent);
      // A choice made while the file was written can say what the file said before, which is then no change to it.
      if (isChanged) for (const [project, queue] of this.chosen) v.setTable(project, QUEUE, queue);
      return null;
    } catch (error) {
      return version === v.version ? error.message : null;
    }
  }

  // ---------- Reading ----------

  // Reads the config files while the panel needs them. The first read tells whether there is a project to filter.
  read() {
    const open = this.takeOpen("home.filter");
    if (open) this.page.showPanel("filter");
    const isNeeded = this.isOpen || this.v.draft.size > 0;
    if (isNeeded || !this.projects.length) this.beginDraw();
    else this.fields.begin();
    if (this.projects.includes(open?.project)) this.show(open.project);
    if (!this.unlisted && !this.projects.includes(this.project)) this.show(this.projects[0] ?? null);
  }

  finishDraw(cx) {
    super.finishDraw(cx);
    if (this.isOpen && this.project !== null && !this.error) this.matches.ask(this.project, this.queue, this.page.isRunning, cx);
    else this.matches.forget();
    if (this.isOpen) this.removed.read(this.page.isRunning, cx);
    else this.removed.forget();
  }

  // Why the config files cannot be read. A draft that is refused leaves the rows, so that it can be corrected.
  get error() {
    return this.unlisted ?? this.v.livePlace(this.project)?.error ?? null;
  }

  // ---------- Drawing ----------

  // A press of `act`, after what is typed in a box is taken.
  pressed(id, act) {
    return pressable(this.t, id, "enabled", (cx) => this.press(act, cx));
  }

  chip(id, name, isOn, act) {
    return flag(this.t, "switch", isOn, this.pressed(`filter-${id}`, act).child(name));
  }

  removable(id, name, act) {
    const { t } = this;
    return this.pressed(`filter-${id}`, act).px(6).py(1).text_size(14).max_w("100%").accessibility_label(`Remove ${name}`)
      .bg(t.background).hover((s) => s.bg(t.hover)).child(`${name} ×`);
  }

  // A button that opens a menu of `options`. Nothing opens while there is nothing to pick, such as before the tracker answers.
  menu(id, { shown, label, options, picked, choose }) {
    const { t } = this;
    const isReady = this.matches.choices !== null && options.length > 0;
    const trigger = pressable(t, `filter-${id}`, isReady ? "enabled" : "disabled", () => {}).px(6).py(1).text_size(14).accessibility_label(label)
      .bg(t.background).when(isReady, (el) => el.hover((s) => s.bg(t.hover)))
      .child(h_flex().items_center().gap(6).child(shown).child(icon("down", 12)));
    if (!isReady) return trigger;
    return this.page.menu.under(t, trigger, { id: `filter-${id}`, options, picked, choose: (option, cx) => this.press(() => choose(option), cx) }, "top_left");
  }

  // A box of text. With `adds` it is empty again after Enter.
  box(id, { label, ...spec }) {
    const { t } = this;
    const state = this.fields.ask(`filter-${id}`, spec);
    return div().id(`filter-${id}`).flex_1().min_w(120).px(8).py(3).bg(t.background).text_size(14).cursor_text()
      .child(state ? Input.new(state).w_full().text_size(14).text_color(t.foreground).accessibility_label(label) : spec.value || " ");
  }

  // A box that adds what is typed, for when the tracker does not say what there is.
  adder(id, label, add) {
    return this.box(id, { label, value: "", placeholder: label, adds: true, commit: (text) => { if (text.trim()) add(text.trim()); } });
  }

  get isWithoutChoices() {
    return this.matches.choicesError !== null;
  }

  some(key, known) {
    const picked = this.queue[key] ?? [];
    const names = [...known, ...picked.filter((name) => !known.includes(name))];
    return [
      this.chip(`${key}-any`, "Any", !picked.length, () => this.set(key, null)),
      ...names.map((name) => this.chip(`${key}-${name}`, name, picked.includes(name), () => this.flip(key, name))),
    ];
  }

  labels(key, label) {
    const { matches, queue } = this;
    const add = (name) => this.add(key, name);
    const left = labelsLeft(matches.choices?.labels ?? [], queue, issuePriorities(this.v, this.project));
    return [
      ...(queue[key] ?? []).map((name) => this.removable(`${key}-${name}`, name, () => this.flip(key, name))),
      this.isWithoutChoices ? this.adder(`${key}-add`, label, add)
        : this.menu(`${key}-add`, { shown: "Add", label, options: left.map((id) => ({ id, name: id })), choose: add }),
    ];
  }

  creator() {
    const { matches, queue } = this;
    const { creator = "" } = queue;
    if (this.isWithoutChoices) return [this.box("creator", { label: "Opened by", value: creator, placeholder: "Anyone", commit: (text) => this.set("creator", text.trim()) })];
    const known = matches.choices?.creators ?? [];
    const names = creator && !known.includes(creator) ? [creator, ...known] : known;
    const options = [{ id: "", name: "Anyone" }, ...names.map((id) => ({ id, name: id }))];
    return [this.menu("creator", { shown: creator || "Anyone", label: "Opened by", options, picked: creator, choose: (name) => this.set("creator", name) })];
  }

  assignee() {
    const picked = assignees(this.queue);
    return people(this.queue).map(({ id, name, isUser }) => isUser
      ? this.removable(`assignee-${id}`, name, () => this.flipAssignee(id))
      : this.chip(`assignee-${id}`, name, picked.includes(id), () => this.flipAssignee(id)));
  }

  text(key, label) {
    const placeholder = exampleOf(key, tracker(this.v, this.project));
    return [this.box(key, { label, value: this.queue[key] ?? "", placeholder, commit: (text) => this.set(key, text.trim()) })];
  }

  status() {
    const known = this.some("status", this.matches.choices?.statuses ?? []);
    if (!this.isWithoutChoices) return known;
    return [...known, this.adder("status-add", "Status", (name) => this.add("status", name))];
  }

  row({ key, name }) {
    const drawn = {
      priority: () => this.some("priority", issuePriorities(this.v, this.project)),
      labels: () => this.labels("labels", "With label"),
      exclude_labels: () => this.labels("exclude_labels", "Without label"),
      status: () => this.status(),
      creator: () => this.creator(),
      assignee: () => this.assignee(),
      raw: () => this.text("raw", "Tracker search"),
      project: () => this.text("project", "Project"),
    };
    return h_flex().id(`filter-row-${key}`).w_full().items_center()
      .child(div().w(84).flex_none().text_color(this.t.muted).child(name))
      .child(h_flex().flex_1().min_w(0).flex_wrap().gap(4).children(drawn[key]()));
  }

  // Which projects there are, with a mark at each that egregore does not start.
  places() {
    const { t } = this;
    const tab = (project) => {
      const isOn = project === this.project;
      const isStarted = hasFilter(this.v.table(project, QUEUE));
      return flag(t, "tab", isOn, this.pressed(`filter-project-${project}`, () => this.show(project))
        .when(!isStarted, (el) => el.accessibility_label(`${this.shortName(project)}, no filter`))
        .child(h_flex().items_center().gap(6).when(!isStarted, (el) => el.child(mark(t, "you"))).child(this.shortName(project))));
    };
    return h_flex().id("filter-projects").w_full().flex_wrap().gap(4).pb(6).border_b(1).border_color(t.border).children(this.projects.map(tab));
  }

  bar(queue) {
    const { t } = this;
    const { text, isPending } = hasFilter(queue) ? this.matches.shown() : { text: "egregore will not start until this has a filter.", isPending: false };
    const isOn = queue.unfiltered === true;
    const left = leftToAdd(queue, tracker(this.v, this.project), this.added).map(({ key, adds }) => ({ id: key, name: adds }));
    const add = iconButton(t, "filter-add", { icon: "plus", label: "Add a condition", fill: t.background }, () => {}).px(6).py(2);
    const adding = { id: "filter-add", options: left, choose: (key, cx) => this.press(() => { this.added = key; }, cx) };
    return h_flex().w_full().items_center().gap(8)
      .child(div().id("filter-matches").flex_1().min_w(0).text_color(t.muted).when(isPending, (el) => el.opacity(PENDING)).child(text))
      .child(this.chip("everything", "Everything", isOn, () => this.flipEverything()))
      .when(left.length > 0, (el) => el.child(this.page.menu.under(t, add, adding, "top_right")));
  }

  bringBack() {
    const { page, project, t } = this;
    const press = (cx) => page.changeIssue(() => bringBackRemoved(project), "Could not bring back the removed issues", cx);
    return h_flex().w_full().child(pressable(t, "filter-bring-back", "enabled", press).px(6).py(1).text_size(14)
      .bg(t.background).hover((s) => s.bg(t.hover)).child("Bring back removed"));
  }

  content() {
    if (this.error) return [div().id("filter-error").w_full().text_color(this.t.red_text).child(this.error)];
    const { queue } = this;
    const refusal = this.refusal ? [div().id("filter-refusal").w_full().text_color(this.t.red_text).child(this.refusal)] : [];
    return [this.bar(queue), ...refusal, ...shownRows(queue, tracker(this.v, this.project), this.added).map((condition) => this.row(condition)),
      ...(this.removed.has(this.project) ? [this.bringBack()] : [])];
  }

  panel() {
    return v_flex().id("queue-filter-panel").mx(14).mb(10).px(12).py(10).gap(8).bg(this.t.raised)
      .when(!this.page.narrow && this.height > 0, (el) => el.max_h(Math.round(this.height * MOST)).overflow_y_scroll())
      .child(this.places())
      .children(this.content());
  }

  draw() {
    this.fields.wake?.();
    return this.isOpen && this.project !== null ? [this.panel()] : [];
  }
}
