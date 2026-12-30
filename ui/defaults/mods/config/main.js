// The Config page: every setting of this computer and of each project, whichever file holds it.
import { View, div } from "gpui-kit";
import { h_flex, v_flex, ScrollHandle } from "gpui-base";
import { nextCommand, pickFolder, readTextFile, shared, theme } from "herdr";
import { configPlaces, configRevision, needsKey, projectAt } from "egregore";
import { keys_page } from "egregore-ui";
import { Controls, icon, mark, readFont } from "./controls.js";
import { Documents } from "./documents.js";
import { Fields } from "./fields.js";
import { Flow } from "./flow.js";
import { Harnesses } from "./harnesses.js";
import { Library } from "./library.js";
import { Models } from "./models.js";
import { Prompts } from "./prompts.js";
import { Rules } from "./rules.js";
import { SaveBar } from "./savebar.js";
import { Setup } from "./setup.js";
import { groupOf, groups, pageWarning, pages, rowsOf, search } from "./settings.js";
import { Templates } from "./templates.js";
import { RULE_FOLDERS, Values, isDocument } from "./values.js";

const NAV = 216;
const HOME = { global: "agents", project: "project" };

export default class Config extends View {
  init(_window, cx) {
    this.v = new Values();
    this.fields = new Fields(this);
    this.controls = new Controls(this);
    this.models = new Models(this);
    this.prompts = new Prompts(this);
    this.flow = new Flow(this);
    this.parts = { library: new Library(this), harnesses: new Harnesses(this), rules: new Rules(this), documents: new Documents(this), templates: new Templates(this) };
    this.savebar = new SaveBar(this);
    this.setup = new Setup(this);
    this.place = null;
    this.ui = { part: HOME.global, heads: {}, node: null, prompt: null, rule: null, doc: null, template: null, harness: null, server: null, serverError: null, used: new Set(), q: "" };
    this.t = theme();
    this.width = 1280;
    this.height = 800;
    this.handle = cx.focus_handle();
    this.menuFocus = cx.focus_handle();
    this.menuScroll = ScrollHandle.new();
    this.scroll = ScrollHandle.new();
    this.models.load(cx);
    cx.spawn(async cx => {
      for (;;) {
        const command = await nextCommand();
        if (command === "focus") this.handle.focus();
        cx.notify();
      }
    });
    this.fields.listen(cx, cx => {
      this.fields.finish(cx);
      if (this.isStale) this.savebar.preview(cx);
      this.isStale = false;
    });
  }

  // What the page is asked to show -------------------------------------------

  go(place, part) {
    this.place = place;
    this.ui.part = pages(place).some(page => page.id === part) ? part : place === null ? HOME.global : HOME.project;
    this.ui.q = "";
    delete this.ui.heads[groupOf(place, this.ui.part)];
    this.savebar.dismiss();
    this.scroll.scroll_to_item(0);
  }

  // Shows the project that `app.config` asked for, once for each time it asks.
  followOpen() {
    const open = shared("config.open");
    if (!open || !this.v.live.length || String(open.at) === localStorage.getItem("opened")) return;
    localStorage.setItem("opened", String(open.at));
    this.go(this.v.live.find(place => place.root !== null && place.root === open.root)?.project ?? null, null);
  }

  shortName(project) {
    const name = project.split("/").pop();
    return this.v.places().filter(place => place.project?.split("/").pop() === name).length > 1 ? project : name;
  }

  // Changes ------------------------------------------------------------------

  // Runs what a press does, after what is typed in a box is taken.
  press(change, cx) {
    this.fields.settleAll(cx);
    this.act(change, cx);
  }

  // Runs what can change the draft, and asks what the draft then does.
  act(change, cx) {
    const { version } = this.v;
    change(cx);
    if (this.v.version !== version) this.changed(cx);
    cx.notify();
  }

  changed(cx) {
    this.savebar.dismiss();
    this.savebar.preview(cx);
    cx.notify();
  }

  // Takes the files as they are now, when they are not as they were.
  readPlaces() {
    const revision = configRevision();
    if (revision === this.placesRead) return;
    this.placesRead = revision;
    this.v.load(configPlaces());
    this.isStale = this.v.draft.size > 0;
  }

  // Adds the project of a folder that the person picks.
  addProject(cx) {
    cx.spawn(async cx => {
      try {
        const folder = await pickFolder({ prompt: "Add project" });
        if (!folder) return;
        const { root, project } = await projectAt(folder);
        this.v.put({ path: this.v.livePlace(null).path, key: ["projects", project, "path"], value: root });
        if (await readTextFile(`${root}/.agents/egregore.toml`) === null) this.v.put({ path: `${root}/.agents/egregore.toml`, text: "" });
        this.v.adding = project;
        this.changed(cx);
      } catch (error) {
        this.savebar.error = error.message;
      }
      cx.notify();
    });
  }

  // Shows the project that was added and starts its setup, once a preview or the files on disk have the project.
  openAdded(cx) {
    const { adding: project } = this.v;
    if (project === null || !this.v.place(project)) return;
    this.v.adding = null;
    this.go(project, HOME.project);
    this.setup.open(project, cx);
  }

  // Draws --------------------------------------------------------------------

  places() {
    const { t, v, controls, place } = this;
    const tab = ({ project, warning }) => {
      const on = project === place;
      return controls.press(`place-${project ?? "global"}`, () => this.go(project, this.ui.part)).role("tab").aria_selected(on).px(12).py(6).flex().items_center().gap(8)
        .when(on, el => el.bg(t.solid).text_color(t.solid_foreground)).when(!on, el => el.hover(s => s.bg(t.hover)))
        .when(warning !== null || project === null && needsKey(), el => el.child(mark(t, "you").id(`place-${project ?? "global"}-mark`))).child(project === null ? "Global" : this.shortName(project));
    };
    const [global, ...projects] = v.places();
    return h_flex().id("places").flex_none().w_full().flex_wrap().items_center().gap(4).px(16).py(12).text_size(16).border_b_2().border_color(t.foreground)
      .when(global !== undefined, el => el.child(tab(global)).child(div().flex_none().w(2).h(24).mx(14).bg(t.foreground)).children(projects.map(tab)))
      .child(controls.iconButton("add-project", "plus", "Add a project", cx => this.addProject(cx)));
  }

  // Whether a page holds a change that is not saved.
  isChanged(page) {
    const { v, place, ui } = this;
    // Reading the rows of every page is slow, and each redraw asks for each page.
    if (!v.draft.size) return false;
    const { path, root } = v.livePlace(place) ?? {};
    const isAt = (change, key) => change.path === path && change.key?.[0] === key;
    if (rowsOf(v, place, page, ui).some(row => row.key.length > 0 && row.type !== "tabs" && v.isChanged(row.on === "computer" ? null : place, row.key))) return true;
    return v.changes().some(change => {
      if (page.id === "agents") return isAt(change, "role_slots") || isAt(change, "harnesses");
      if (page.id === "skills") return isAt(change, "agents") && ["skills", "exclude_skills"].includes(change.key[2]);
      if (page.id === "commands") return isAt(change, "agents") && change.key[2] === "commands";
      if (page.id === "guard") return change.path === `${root}/.agents/guardrails` || change.path === `${root}/.agents/protected`;
      if (page.id === "templates") return v.livePlace(place)?.templates.some(template => template.path === change.path);
      if (page.id === "files") return isDocument(change.path) && v.ownerOf(change.path)?.root === root;
      if (page.rules) return change.path.startsWith(`${root}/${RULE_FOLDERS[page.rules]}/`);
      return false;
    });
  }

  nav() {
    const { t, place, ui, controls } = this;
    const isSearch = ui.q.trim() !== "";
    const dot = isOn => div().when(isOn, el => el.id("dot").tooltip("Not saved").size(8).flex_none().rounded_full().bg(t.ring));
    const item = (page, i, list) => {
      const on = !isSearch && page.id === ui.part;
      const joins = page.who && list[i - 1]?.who;
      return controls.press(`page-${page.id}`, () => this.go(place, page.id)).relative().w_full().pr(14).py(7).flex().items_center().gap(12).aria_selected(on)
        .pl(page.who ? 15 : 38).when(on, el => el.bg(t.solid).text_color(t.solid_foreground)).when(!on, el => el.hover(s => s.bg(t.hover)))
        .when(Boolean(joins), el => el.child(div().absolute().left(19).top(-12).w(2).h(24).bg(t.border)))
        .when(page.who !== undefined, el => el.child(mark(t, page.who, { isOnSolid: on }))).child(div().flex_1().min_w(0).child(page.name)).child(dot(this.isChanged(page)));
    };
    const group = ([name, list]) => {
      const isOpen = ui.heads[name] ?? (!isSearch && list.some(page => page.id === ui.part));
      return v_flex().w_full().child(controls.press(`group-${name}`, () => { ui.heads[name] = !isOpen; }).w_full().px(14).py(7).flex().items_center().font_semibold().hover(s => s.bg(t.hover))
        .child(div().flex_1().child(name)).child(dot(!isOpen && list.some(page => this.isChanged(page)))).child(icon(isOpen ? "up" : "down", 14))).children(isOpen ? list.map(item) : []);
    };
    const find = this.controls.text("config-find", { value: ui.q, placeholder: "Search settings", live: true, commit: (text, cx) => { ui.q = text; cx.notify(); } }, el => el.w_full());
    return v_flex().id("config-nav").w(NAV).flex_none().h_full().py(14).border_r_1().border_color(t.border).overflow_y_scroll()
      .child(div().px(14).pb(10).child(find)).children(groups(place).map(group))
      .when(place !== null, el => el.child(div().flex_1()).child(this.setup.navButton()));
  }

  found() {
    const { t, v, place, ui, controls } = this;
    const query = ui.q.trim().toLowerCase();
    const { pages: named, rows } = search(v, place, query, ui);
    const words = this.prompts.found(query);
    return [
      ...(named.length ? [div().mb(18).child(controls.picks(named.map(page => controls.button(`found-${page.id}`, page.name, () => this.go(place, page.id)))))] : []),
      ...rows.flatMap(([page, found]) => [controls.heading(page.name), ...found.map(row => row.slot ? this.foundSlot(row) : controls.row(row))]),
      ...(words.length ? [controls.heading("Placeholders"), ...words.map(([name, meaning]) => this.prompts.meaning(name, meaning))] : []),
      ...(named.length || rows.length || words.length ? [] : [div().text_color(t.muted).child("No setting matches.")]),
    ];
  }

  foundSlot(row) {
    return h_flex().w_full().max_w(860).items_center().gap(16).py(9).border_b_1().border_color(this.t.border).child(div().w(200).flex_none().child(row.name)).child(this.parts.harnesses.cell({ ...row, name: row.column }));
  }

  page(page) {
    const { v, place, ui, controls, parts } = this;
    const warning = pageWarning(v, place, page.id);
    const own = v.place(place);
    const title = div().text_size(30).line_height(1.2).font_semibold().child(page.title ?? page.name);
    const isBlocked = page.id === "project" && place !== null && v.isRead(place) && !v.hasOwn(place, ["pickup"]);
    const alerts = [
      isBlocked && [`egregore will not start while ${this.shortName(place)} has no queue filter.`, this.setup.isShown() ? null : this.setup.startButton()],
      own?.error && [own.error], warning && [warning],
    ].filter(Boolean);
    const drawn = {
      flow: () => this.flow.draw(), agents: () => parts.harnesses.draw(), skills: () => parts.library.draw("skills"), commands: () => parts.library.draw("commands"),
      files: () => parts.documents.draw(), templates: () => parts.templates.draw(), prompts: () => this.prompts.draw(), placeholders: () => this.prompts.glossary(),
    };
    return [
      h_flex().w_full().mb(14).items_center().justify_between().child(title).when(page.id === "flow", el => el.child(this.flow.legend())),
      ...alerts.map(([text, action]) => controls.alert(text, action)),
      // The window draws the keys itself, so that no mod sees one that is typed.
      ...(page.id === "keys" ? [keys_page()] : []),
      ...rowsOf(v, place, page, ui).map(row => controls.row(row)),
      ...(drawn[page.id]?.() ?? []),
      ...(page.rules && place !== null ? [parts.rules.draw(page.rules)] : []),
    ];
  }

  main() {
    const { v, place, ui, t } = this;
    if (!v.live.length) return [div().text_color(t.muted).child(v.error ?? "Reading the config files…")];
    if (ui.q.trim()) return this.found();
    return this.page(pages(place).find(page => page.id === ui.part) ?? pages(place)[0]);
  }

  render() {
    this.t = theme();
    readFont();
    this.readPlaces();
    if (this.v.live.length && !this.v.place(this.place)) this.place = null;
    this.followOpen();
    if (!pages(this.place).some(page => page.id === this.ui.part)) this.ui.part = pages(this.place)[0].id;
    this.fields.begin();
    this.mainWidth = this.width - NAV - 64 - this.setup.widthBeside();
    const { t, setup } = this;
    const drawn = v_flex().id("config").size_full().min_h(0).bg(t.background).text_color(t.foreground).text_size(15).line_height(1.4).track_focus(this.handle)
      .on_key_down((e, cx) => { if (e.key === "tab" && !this.byKeyboard) { this.byKeyboard = true; cx.notify(); } })
      .on_mouse_down("left", (_e, cx) => { if (this.byKeyboard) { this.byKeyboard = false; cx.notify(); } })
      .on_size_change(({ width, height }, cx) => {
        this.width = width;
        this.height = height;
        cx.notify();
      })
      .child(this.places())
      .child(h_flex().flex_1().min_h(0).w_full().items_start().child(this.nav())
        .child(v_flex().id("config-main").flex_1().min_w(0).h_full().overflow_y_scrollbar().track_scroll(this.scroll).px(32).pt(24).pb(40).children(this.main()))
        .when(setup.isShown() && setup.isBeside(), el => el.child(setup.draw())))
      .when(setup.isShown() && !setup.isBeside(), el => el.child(setup.draw()))
      .child(this.savebar.draw());
    this.fields.wake?.();
    return drawn;
  }
}
