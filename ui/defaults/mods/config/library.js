// The skills and commands, with a column for each role whose agents can get them.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { home } from "herdr";
import { ROLES } from "./settings.js";
import { shipped } from "./shipped.js";

export const baseName = path => path.split(/[/:]/).pop().replace(/\.md$/, "");
// The skills that a role always gets. Every archon but the aeon counts as the role "archon".
export function baselineSkills(role) {
  const known = ROLES.some(([name]) => name === role) ? role : "archon";
  return shipped().prompts.filter(prompt => prompt.reader === "skill" && prompt.roles.includes(known));
}

// A skill can describe itself at length, and its first sentence says what it is.
const firstSentence = text => text.match(/^.*?[.!?](?=\s|$)/s)?.[0] ?? text;
// The path of an entry or of a declared folder, in one spelling for both.
export const fullPath = (path, root) => path.startsWith("~/") ? `${home()}${path.slice(1)}` : path.startsWith("/") ? path : `${root ?? ""}/${path}`;

const GLOBAL = { place: null, under: [] };
// The table of this computer's config for one project alone.
export const onlyIn = project => ({ place: null, under: ["projects", project] });

export class Library {
  constructor(page) {
    this.page = page;
  }

  // The paths that a table declares in one of a role's lists.
  declared({ place, under }, role, key) {
    const { v } = this.page;
    return (v.value(place, [...under, "agents", role, key]) ?? []).map(path => fullPath(path, v.livePlace(place)?.root));
  }

  // The tables that say what the agents of the place on the page get. A person's own files go into this computer's config,
  // also those for one project, because the project's file is shared.
  tables() {
    const { place } = this.page;
    return place === null ? [GLOBAL] : [GLOBAL, onlyIn(place), { place, under: [] }];
  }

  // The table that a tick in a group writes to.
  tableOf(group) {
    const { place } = this.page;
    return group.place === null && place !== null ? onlyIn(place) : { place, under: [] };
  }

  // Whether `tables` give a role an entry: they declare it or its folder, and no table of the place excludes it.
  gets(tables, role, kind, path) {
    const given = tables.flatMap(table => this.declared(table, role, kind));
    const left = kind === "skills" ? this.tables().flatMap(table => this.declared(table, role, "exclude_skills")) : [];
    const covers = paths => paths.some(folder => folder === path || path.startsWith(`${folder.replace(/\/$/, "")}/`));
    return covers(given) && !covers(left);
  }

  give(group, role, kind, entry) {
    const { v } = this.page;
    const table = this.tableOf(group);
    const { place } = table;
    const tables = this.givers(group);
    const root = v.livePlace(place)?.root;
    const path = fullPath(entry.path, root);
    const key = name => [...table.under, "agents", role, name];
    const without = name => (v.value(place, key(name)) ?? []).filter(item => fullPath(item, root) !== path);
    const put = (name, list) => v.set(place, key(name), list.length ? list : null);
    const isGiven = this.gets(tables, role, kind, path);
    if (kind === "skills") put("exclude_skills", without("exclude_skills"));
    if (isGiven) put(kind, without(kind));
    if (this.gets(tables, role, kind, path) !== isGiven) return;
    // A folder or Global still gives it, so it is left out by name.
    if (isGiven && kind === "skills") return put("exclude_skills", [...without("exclude_skills"), entry.path]);
    if (!isGiven) put(kind, [...without(kind), entry.path]);
  }

  // The tables that can give an entry of a group: a person's own entry comes from Global or from the project's own table.
  givers(group) {
    const table = this.tableOf(group);
    return group.place === null && this.page.place !== null ? [GLOBAL, table] : [table];
  }

  groups(place, kind) {
    const { v } = this.page;
    const yours = { name: "Yours", where: `~/.claude/${kind}, ~/.agents/${kind}`, entries: v.livePlace(null)?.[kind] ?? [], place: null };
    const project = { name: "From this project", where: `.agents/${kind}`, entries: v.livePlace(place)?.[kind] ?? [], place };
    const skills = shipped().prompts.filter(prompt => prompt.reader === "skill").map(({ name, about }) => ({ name, description: about, path: null }));
    return [...(place === null ? [] : [project]), yours, ...(kind === "skills" ? [{ name: "From egregore", where: "", entries: skills, place: null }] : [])]
      .filter(group => group.entries.length);
  }

  tick(kind, group, entry, [role, roleName]) {
    const { t, place, controls, v } = this.page;
    const id = `tick-${kind}-${group.name}-${entry.name}-${role}`;
    const label = `${entry.name}, ${roleName}`;
    const isBaseline = entry.path === null && baselineSkills(role).some(skill => skill.name === entry.name);
    const table = this.tableOf(group);
    const path = entry.path === null ? null : fullPath(entry.path, v.livePlace(group.place)?.root);
    // Nothing leaves out a skill of egregore or a command of Global.
    const isLocked = path === null || kind === "commands" && place !== null && group.place === null && this.gets([GLOBAL], role, kind, path);
    const on = isBaseline || path !== null && this.gets(this.givers(group), role, kind, path);
    const box = isLocked ? div().id(id).accessibility_label(label).when(on, el => el.tooltip(entry.path === null ? "From egregore" : "From Global")) : controls.press(id, () => this.give(group, role, kind, entry), { label });
    const fill = isLocked ? on ? t.muted : t.raised : on ? t.solid : t.raised;
    const isChanged = !isLocked && [kind, "exclude_skills"].some(key => v.isChanged(table.place, [...table.under, "agents", role, key]) && this.changes(table, role, key, entry));
    return div().w(96).flex_none().pr(16).when(isChanged, el => el.border_b_3().border_color(t.ring))
      .child(box.role("check_box").aria_selected(on).size(22).bg(fill).when(isLocked, el => el.opacity(0.45))
        .when(!isLocked, el => el.border_2().border_color(on ? t.solid : t.muted).hover(s => s.border_color(t.foreground))));
  }

  // Whether the draft adds or removes this very entry in one of a role's lists.
  changes({ place, under }, role, key, entry) {
    const { v } = this.page;
    const { path, key: at } = v.target(place, [...under, "agents", role, key]);
    const held = list => (list ?? []).includes(entry.path);
    return held(v.value(place, [...under, "agents", role, key])) !== held(v.onDisk({ path, key: at }));
  }

  draw(kind) {
    const { t, place } = this.page;
    const one = kind.slice(0, -1);
    const roles = ROLES.filter(([role]) => place === null || role !== "aeon");
    const locked = [
      ...(place === null ? [] : [` What you choose under Yours applies to this project only, and egregore keeps it on this computer.`]),
      ...(kind === "skills" ? [" Grey marks come from egregore, and you cannot change them."] : place === null ? [] : [" Grey marks come from Global, and you cannot change them here."]),
    ].join("");
    const groups = this.groups(place, kind).map(group => v_flex().w_full().max_w(860).mt(14)
      .child(h_flex().w_full().items_end().pb(6).border_b_1().border_color(t.border)
        .child(v_flex().flex_1().min_w(0).child(div().font_medium().child(group.name)).when(Boolean(group.where), el => el.child(div().text_size(13).text_color(t.muted).child(group.where))))
        .children(roles.map(([, name]) => div().w(96).flex_none().text_size(13).font_medium().text_color(t.muted).child(name))))
      .children(group.entries.map(entry => h_flex().w_full().items_center().py(8).border_b_1().border_color(t.border)
        .child(v_flex().id(`${kind}-${group.name}-${entry.name}`).flex_1().min_w(0).pr(16).when(entry.path !== null, el => el.tooltip(entry.path))
          .child(div().font_semibold().child(kind === "commands" ? `/${entry.name}` : entry.name)).child(div().text_size(13).text_color(t.muted).child(firstSentence(entry.description))))
        .children(roles.map(role => this.tick(kind, group, entry, role))))));
    return [div().max_w(650).mb(4).text_color(t.muted).child(`Choose which agents get each ${one}.${locked}`), ...groups,
      ...(groups.length ? [] : [div().text_color(t.muted).child("None yet.")])];
  }
}
