// The templates that a person can edit: a project's own, Global's, or the ones egregore ships.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { message } from "egregore";
import { mono } from "./controls.js";
import { templateName } from "./prompts.js";
import { shipped } from "./shipped.js";

// The one-line signature needs no tall box.
const SHORT = 76;
const braces = name => `{{${name}}}`;

export class Templates {
  constructor(page) {
    this.page = page;
  }

  editor(template) {
    const { t, v, place, controls } = this.page;
    const { name, path, source, inherited, unfilled, error } = template;
    const text = v.draft.get(path)?.text ?? template.text;
    const isOwn = source === "file";
    // Text that says what the place gets anyway needs no file.
    const commit = next => {
      v.setText(path, next === inherited ? null : next);
     
    };
    const height = name === "comment-signature" ? SHORT : Math.max(300, this.page.height - 250);
    const { placeholders } = shipped().templates.find(template => template.name === name);
    const notes = [error, v.refusal(path)].filter(Boolean);
    return v_flex().w_full().max_w(860)
      .child(h_flex().w_full().min_h(30).items_center().text_color(t.muted)
        .child(isOwn ? mono(div().id("template-path").flex_1().min_w(0).text_size(13.5)).child(path) : div().flex_1().child(message(source === "defaults" ? "config-template-from-global" : "config-template-from-egregore")))
        .when(isOwn, el => el.child(controls.iconButton("template-reset", "reset", message("config-template-reset"), () => v.setText(path, null)))))
      .child(controls.lines(`template-${path}`, { value: text, isCode: true, live: true, rows: 1, grows: null, height, commit }))
      .children(notes.map(note => div().mt(6).text_color(t.red_text).child(note)))
      .when(unfilled.length > 0, el => el.child(div().mt(8).child(controls.alert(message("config-template-unfilled", { placeholders: unfilled.map(braces).join(", ") })))))
      .when(name === "comment-signature", el => el.child(div().mt(10).child(controls.help("template-help", message("config-template-comment-signature-help")))))
      .when(placeholders.length > 0, el => el.child(v_flex().mt(14).children(placeholders.map(({ name, meaning }) => this.page.prompts.meaning(name, meaning)))));
  }

  draw() {
    const { v, place, ui, controls } = this.page;
    const templates = v.place(place)?.templates ?? [];
    const shown = templates.find(template => template.name === ui.template) ?? templates[0];
    if (!shown) return [];
    const choice = ({ name }) => controls.choice(`template-${name}`, templateName(name), name === shown.name, () => { ui.template = name; });
    return [controls.picks(templates.map(choice)), div().mt(10).child(this.editor(shown))];
  }
}
