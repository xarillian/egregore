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

export class Library {
  constructor(page) {
    this.page = page;
  }

  // The paths that a place declares in one of a role's lists.
  declared(place, role, key) {
    const { v } = this.page;
    return (v.value(place, ["agents", role, key]) ?? []).map(path => fullPath(path, v.livePlace(place)?.root));
  }

  // Whether what `place` declares gives a role an entry: the entry or its folder is declared, and neither Global nor the
  // project on the page excludes it.
  gets(place, role, kind, path) {
    const given = this.declared(place, role, kind);
    const left = kind === "skills" ? [...new Set([null, this.page.place])].flatMap(place => this.declared(place, role, "exclude_skills")) : [];
    const covers = paths => paths.some(folder => folder === path || path.startsWith(`${folder.replace(/\/$/, "")}/`));
    return covers(given) && !covers(left);
  }

  give(place, role, kind, entry) {
    const { v } = this.page;
    const root = v.livePlace(place)?.root;
    const path = fullPath(entry.path, root);
    const key = name => ["agents", role, name];
    const without = name => (v.value(place, key(name)) ?? []).filter(item => fullPath(item, root) !== path);
    const put = (name, list) => v.set(place, key(name), list.length ? list : null);
    const isGiven = this.gets(place, role, kind, path);
    if (kind === "skills") put("exclude_skills", without("exclude_skills"));
    if (isGiven) put(kind, without(kind));
    if (this.gets(place, role, kind, path) !== isGiven) return;
    // A folder still gives it, so it is left out by name.
    if (isGiven && kind === "skills") return put("exclude_skills", [...without("exclude_skills"), entry.path]);
    if (!isGiven) put(kind, [...without(kind), entry.path]);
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
    // What Global gives, and what egregore gives, is not this place's to change.
    const isLocked = entry.path === null || group.place !== place;
    const on = isBaseline || entry.path !== null && this.gets(group.place, role, kind, fullPath(entry.path, v.livePlace(group.place)?.root));
    const box = isLocked ? div().id(id).accessibility_label(label).when(on, el => el.tooltip(entry.path === null ? "From egregore" : "From Global")) : controls.press(id, () => this.give(place, role, kind, entry), { label });
    const fill = isLocked ? on ? t.muted : t.raised : on ? t.solid : t.raised;
    const isChanged = !isLocked && [kind, "exclude_skills"].some(key => v.isChanged(place, ["agents", role, key]) && this.changes(place, role, key, entry));
    return div().w(96).flex_none().pr(16).when(isChanged, el => el.border_b_3().border_color(t.ring))
      .child(box.role("check_box").aria_selected(on).size(22).bg(fill).when(isLocked, el => el.opacity(0.45))
        .when(!isLocked, el => el.border_2().border_color(on ? t.solid : t.muted).hover(s => s.border_color(t.foreground))));
  }

  // Whether the draft adds or removes this very entry in one of a role's lists.
  changes(place, role, key, entry) {
    const { v } = this.page;
    const { path, key: at } = v.target(place, ["agents", role, key]);
    const held = list => (list ?? []).includes(entry.path);
    return held(v.value(place, ["agents", role, key])) !== held(v.onDisk({ path, key: at }));
  }

  draw(kind) {
    const { t, place } = this.page;
    const one = kind.slice(0, -1);
    const roles = ROLES.filter(([role]) => place === null || role !== "aeon");
    const locked = kind === "skills" ? ` Grey marks come from egregore${place === null ? "" : " or Global"}, and you cannot change them here.`
      : place === null ? "" : " Grey marks come from Global, and you cannot change them here.";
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
