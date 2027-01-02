// What egregore sends to models: its prompts and skills, to read, and what each placeholder in them stands for.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { message } from "egregore";
import { icon, mono } from "./controls.js";
import { shipped } from "./shipped.js";

const READERS = ["implementation", "reviewer", "spec", "issue", "aeon", "every", "hook", "judge", "skill"];
export const templateName = name => message(`config-template-${name}`);
const templateLink = name => message("config-template-link", { template: templateName(name) });
// Placeholders that hold the text of a template.
const FROM_TEMPLATE = { agent_marker: "comment-signature" };
const braces = name => `{{${name}}}`;
const uses = (text, name) => text.includes(braces(name));

// The names of the prompts that use each placeholder. It reads each text once, because a render that takes over 50 ms fails.
function promptsByPlaceholder(prompts) {
  const users = new Map();
  for (const { name, text } of prompts) {
    for (const placeholder of new Set(Array.from(text.matchAll(/\{\{([^{}]+)\}\}/g), match => match[1]))) {
      if (!users.has(placeholder)) users.set(placeholder, []);
      users.get(placeholder).push(name);
    }
  }
  return users;
}

// The prompts called `names`, each followed by its parts. A part whose prompt is shown is listed under it alone.
export function withParts(names) {
  const all = shipped().prompts;
  const parts = names.flatMap(name => [name, ...all.filter(prompt => prompt.part_of === name).map(prompt => prompt.name)]);
  const shown = all.filter(prompt => parts.includes(prompt.name));
  return shown.filter(prompt => !parts.includes(prompt.part_of)).sort((a, b) => parts.indexOf(a.name) - parts.indexOf(b.name))
    .flatMap(prompt => [prompt, ...shown.filter(part => part.part_of === prompt.name)]);
}

export class Prompts {
  constructor(page) {
    this.page = page;
    // What `promptsByPlaceholder` returned, once the glossary asks.
    this.users = null;
  }

  usersOf(name) {
    this.users ??= promptsByPlaceholder(shipped().prompts);
    return this.users.get(name) ?? [];
  }

  // One prompt, which opens to show its whole text.
  row(prompt) {
    const { t, ui, controls } = this.page;
    const isOpen = ui.prompt === prompt.name;
    const isPart = prompt.part_of !== null;
    return v_flex().w_full().max_w(860).border_b_1().border_color(t.border).when(isPart, el => el.pl(24))
      .child(controls.press(`prompt-${prompt.name}`, () => { ui.prompt = isOpen ? null : prompt.name; }, { label: prompt.name }).w_full().py(11).flex().items_center().gap(12)
        .child(v_flex().flex_1().min_w(0).child(mono(div().text_size(14).font_semibold()).child(prompt.name))
          .child(div().max_w(640).mt(2).text_size(14).line_height(1.45).text_color(t.muted).child(prompt.about))))
      .when(isOpen, el => el.child(this.text(prompt)));
  }

  text(prompt) {
    const { t } = this.page;
    const used = Object.entries(shipped().placeholders).filter(([name]) => uses(prompt.text, name));
    return v_flex().w_full().mb(12)
      .child(mono(div().id(`text-${prompt.name}`)).tooltip(prompt.source).w_full().px(12).py(10).bg(t.raised).max_h(420).overflow_y_scroll().text_size(13).line_height(1.55)
        .child(prompt.text.trim()))
      .children(used.map(([name, meaning]) => this.meaning(name, meaning)));
  }

  // What a placeholder stands for, and the template that fills it.
  meaning(name, meaning) {
    const { t, controls } = this.page;
    const template = FROM_TEMPLATE[name];
    return h_flex().w_full().max_w(1000).items_start().gap(18).py(8).border_b_1().border_color(t.border).line_height(1.45)
      .child(mono(div().w(290).flex_none().text_size(13.5).font_medium()).child(braces(name))).child(div().flex_1().min_w(0).child(controls.prose(`meaning-${name}`, meaning, t.foreground)))
      .when(template !== undefined, el => el.child(controls.press(`template-of-${name}`, () => this.openTemplate(template)).underline().child(templateLink(template))));
  }

  openTemplate(name) {
    this.page.go(null, "templates");
    this.page.ui.template = name;
  }

  draw() {
    const { t, controls } = this.page;
    return READERS.flatMap(reader => {
      const names = shipped().prompts.filter(prompt => prompt.reader === reader).map(prompt => prompt.name);
      return names.length ? [controls.heading(message(`config-reader-${reader}`)).mb(0).pb(4).w_full().max_w(860).border_b_1().border_color(t.border), ...withParts(names).filter(prompt => prompt.reader === reader).map(prompt => this.row(prompt))] : [];
    });
  }

  // Every placeholder that egregore fills in, with the prompts that use it.
  glossary() {
    const { t, ui, controls } = this.page;
    const { templates } = shipped();
    const placeholders = this.placeholders();
    const used = name => [
      ...this.usersOf(name).map(prompt => ({ label: prompt, open: () => { this.page.go(null, "prompts"); ui.prompt = prompt; } })),
      ...templates.filter(template => template.placeholders.some(placeholder => placeholder.name === name))
        .map(template => ({ label: templateLink(template.name), open: () => this.openTemplate(template.name) })),
    ];
    const link = (name, { label, open }) => mono(controls.press(`used-${name}-${label}`, open, { label })).text_size(13).underline().child(label);
    const cell = name => {
      const names = used(name);
      const isShut = names.length > 3 && !ui.used.has(name);
      return v_flex().w(230).flex_none().items_start()
        .when(names.length > 3, el => el.child(controls.press(`used-${name}`, () => { if (!ui.used.delete(name)) ui.used.add(name); }).flex().items_center().gap(4).child(message("config-placeholder-places", { count: names.length })).child(icon(isShut ? "down" : "up", 14))))
        .children(isShut ? [] : names.map(place => link(name, place)));
    };
    const row = (a, b, c) => h_flex().w_full().items_start().gap(18).border_b_1().border_color(t.border).py(8).line_height(1.45).child(a).child(b).child(c);
    return [v_flex().w_full().max_w(1000)
      .child(row(div().w(270).flex_none().child(message("config-placeholder-column-name")), div().flex_1().child(message("config-placeholder-column-meaning")), div().w(230).flex_none().child(message("config-placeholder-column-used"))).text_size(13).font_medium().text_color(t.muted))
      .children(Object.entries(placeholders).map(([name, meaning]) => row(mono(div().w(270).flex_none().text_size(13.5).font_medium()).child(braces(name)), div().flex_1().min_w(0).child(controls.prose(`means-${name}`, meaning, t.foreground)), cell(name))))];
  }

  // What each placeholder stands for, in a prompt or else in a template.
  placeholders() {
    const { placeholders, templates } = shipped();
    const ofTemplates = templates.flatMap(template => template.placeholders.map(({ name, meaning }) => [name, meaning]));
    return Object.fromEntries(Object.entries({ ...Object.fromEntries(ofTemplates), ...placeholders }).sort(([a], [b]) => a < b ? -1 : 1));
  }

  // The placeholders that a search finds.
  found(query) {
    if (query.length < 2) return [];
    return Object.entries(this.placeholders()).filter(([name]) => braces(name).toLowerCase().includes(query));
  }
}
