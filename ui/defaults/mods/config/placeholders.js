// The placeholders that a person adds: each a name, and the text that egregore puts in its place in a template.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { message } from "egregore";
import { mono } from "./controls.js";
import { placeholderName } from "./values.js";

const braces = name => `{{${name}}}`;

export class Placeholders {
  constructor(page) {
    this.page = page;
  }

  row({ name, text, isChanged }) {
    const { t, v, place, controls } = this.page;
    const { path } = v.livePlace(place).placeholders;
    const refusal = v.refusal(path, [name]);
    const commit = next => { v.setPlaceholder(place, name, next.trim()); };
    return v_flex().id(`own-${name}`).relative().w_full().py(8).border_b_1().border_color(t.border)
      .when(isChanged, el => el.child(div().absolute().top(0).bottom(0).left(-13).w(3).bg(t.ring)))
      .child(h_flex().w_full().items_center().gap(18)
        .child(mono(div().w(270).flex_none().text_size(13.5).font_medium()).child(braces(name)))
        .child(div().flex_1().min_w(0).child(controls.lines(`own-text-${name}`, { value: text, live: true, rows: 1, grows: 6, placeholder: message("config-placeholder-text", { name }), commit })))
        .child(controls.iconButton(`own-delete-${name}`, "x", message("config-placeholder-delete"), () => v.setPlaceholder(place, name, null), { label: message("config-placeholder-delete-label", { name }) })))
      .when(refusal !== null, el => el.child(div().mt(6).text_color(t.red_text).child(refusal ?? "")));
  }

  // One that a project has from Global. It is changed there, or replaced by one of the project's with the same name.
  inherited({ name, text }) {
    const { t } = this.page;
    return h_flex().id(`global-${name}`).w_full().items_start().gap(18).py(8).border_b_1().border_color(t.border).line_height(1.45)
      .child(mono(div().w(270).flex_none().text_size(13.5).font_medium()).child(braces(name)))
      .child(div().flex_1().min_w(0).text_color(t.muted).child(text))
      .child(div().flex_none().text_size(13).text_color(t.muted).child(message("config-placeholders-from-global")));
  }

  // Takes a name with its braces too, as a template writes it.
  add(written) {
    const { v, place } = this.page;
    const name = placeholderName(written);
    if (name && !v.placeholders(place).some(own => own.name === name)) v.setPlaceholder(place, name, "");
  }

  draw() {
    const { t, v, place, controls } = this.page;
    const own = v.placeholders(place);
    const global = place === null ? [] : v.placeholders(null).filter(({ name }) => !own.some(nearer => nearer.name === name));
    const { error } = v.place(place).placeholders;
    return [v_flex().w_full().max_w(1000).mb(30)
      .child(controls.heading(message("config-placeholders-own")).mt(0))
      .child(controls.help("own-help", message("config-placeholders-own-help")))
      .when(error !== null, el => el.child(div().mt(6).text_color(t.red_text).child(error ?? "")))
      .children(own.map(placeholder => this.row(placeholder)))
      .children(global.map(placeholder => this.inherited(placeholder)))
      .child(div().mt(12).child(controls.adder("own-new", { name: message("config-placeholder-add"), hint: message("config-placeholder-add-hint"), add: name => this.add(name) }))),
    controls.heading(message("config-placeholders-shipped")).mt(0),
    ...this.page.prompts.glossary()];
  }
}
