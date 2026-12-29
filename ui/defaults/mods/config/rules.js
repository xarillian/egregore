// The triage rules and lints of a project, each a file of one question and its answers.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { icon } from "./controls.js";
import { ruleRows } from "./settings.js";

const title = name => name.replace(/_/g, " ").replace(/^./, first => first.toUpperCase());

export class Rules {
  constructor(page) {
    this.page = page;
  }

  draw(kind) {
    const { t, v, place, ui, controls } = this.page;
    const one = kind === "lints" ? "lint" : "rule";
    const files = v.rules(place, kind);
    return v_flex().w_full().max_w(860).mt(30)
      .child(h_flex().w_full().items_center().border_b_1().border_color(t.border).pb(4)
        .child(div().flex_1().text_size(18).font_semibold().child(kind === "lints" ? "Lints" : "Rules"))
        .child(controls.iconButton(`new-${one}`, "plus", `Add a ${one}`, () => { ui.rule = v.addRule(place, kind); })))
      .children(files.map(file => this.file(file, kind, one)))
      .when(!files.length, el => el.child(div().py(11).text_color(t.muted).child("None yet.")));
  }

  file(file, kind, one) {
    const { t, v, ui, controls } = this.page;
    const isOpen = ui.rule === file.path;
    const isOn = file.rule?.options.enabled !== false;
    const head = controls.press(`rule-${file.name}`, () => { ui.rule = isOpen ? null : file.path; }, { title: file.path, label: title(file.name) }).flex_1().min_w(0).py(11).flex().items_center().gap(12)
      .text_color(isOn ? t.foreground : t.muted).child(div().flex_1().min_w(0).child(title(file.name))).child(icon(isOpen ? "up" : "down", 14));
    const refusals = [...new Set(v.refusals().filter(({ path }) => path === file.path).map(({ reason }) => reason))];
    return v_flex().relative().w_full().border_b_1().border_color(t.border)
      .when(file.isChanged, el => el.child(div().absolute().top(0).bottom(0).left(-13).w(3).bg(t.ring)))
      .child(h_flex().w_full().items_center().gap(12).child(head)
        .when(kind === "lints" && file.rule !== null, el => el.child(controls.flag(`enable-${file.name}`, isOn, `Enable ${title(file.name)}`, () => v.setRule(file, ["enabled"], isOn ? false : null)))))
      .children(refusals.map(reason => div().mb(8).text_color(t.red_text).child(reason)))
      .when(isOpen, el => el.child(v_flex().w_full().pb(14).gap(8).children(file.rule ? this.open(file) : [div().text_color(t.red_text).child(file.error ?? "")])
        .child(h_flex().justify_end().child(controls.button(`delete-${file.name}`, `Delete ${one}`, () => { v.deleteRule(file); ui.rule = null; })))));
  }

  open(file) {
    const { v, controls, place } = this.page;
    const { question, answers } = file.rule;
    const text = (id, value, key, rows, label) => controls.lines(id, { value, rows, grows: 16, live: true, placeholder: label, commit: (next, cx) => { v.setRule(file, key, next.trim()); this.page.changed(cx); } });
    return [
      text(`ask-${file.path}`, question, ["instructions"], 4, "Question"),
      ...answers.map(({ name, text: meaning, passes }) => h_flex().w_full().items_start().gap(12)
        .child(v_flex().w(180).flex_none().gap(6).pt(6).child(div().font_semibold().child(name))
          .child(controls.picks([controls.choice(`${file.name}-${name}-passes`, "Passes", passes, () => v.setPasses(file, name, true)), controls.choice(`${file.name}-${name}-fails`, "Fails", !passes, () => v.setPasses(file, name, false))])))
        .child(div().flex_1().min_w(0).child(text(`answer-${file.path}-${name}`, meaning, ["criteria", name], 3, "What this answer means")))),
      ...ruleRows(v, place, file).map(row => div().pl(20).child(controls.row(row))),
    ];
  }
}
