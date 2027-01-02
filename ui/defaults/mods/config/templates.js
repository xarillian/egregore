// The templates that a person can edit: a project's own, Global's, or the ones egregore ships, and a project's issue
// templates, which a person can also add and delete.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { mono } from "./controls.js";
import { TEMPLATE_NAMES } from "./prompts.js";
import { shipped } from "./shipped.js";

const SOURCES = { defaults: "From Global", egregore: "From egregore" };
const HELP = { "comment-signature": "Agents end every comment that they post on an issue or a change with this text. egregore adds a hidden tag after it, to tell an agent's comments from yours. If the text is empty, comments have no visible signature." };
// The one-line signature needs no tall box.
const SHORT = 76;
// What a tab calls an issue template, whose own name often repeats what it is.
const label = name => name.replace(/ (issue )?template$/i, "");
const braces = name => `{{${name}}}`;

export class Templates {
  constructor(page) {
    this.page = page;
    // What the form that adds an issue template holds, or null while it is closed.
    this.adding = null;
  }

  toggle() {
    this.adding = this.adding ? null : { text: "", error: null };
  }

  add() {
    const { v, place, ui, fields } = this.page;
    const { adding } = this;
    adding.text = fields.typed("issue-template-name") ?? "";
    const name = adding.text.trim();
    adding.error = v.refusedIssueTemplate(place, name);
    if (adding.error) return;
    this.adding = null;
    ui.template = v.addIssueTemplate(place, name);
  }

  form() {
    const { t, controls } = this.page;
    const { text, error } = this.adding;
    return v_flex().w_full().max_w(420).mt(10).gap(6)
      .child(controls.text("issue-template-name", { value: text, placeholder: "Name of the issue template", adds: true, commit: () => this.add() }))
      .when(error !== null, el => el.child(div().id("issue-template-refused").text_color(t.red_text).child(error ?? "")))
      .child(h_flex().gap(4).child(controls.choice("issue-template-add", "Add", true, () => this.add())).child(controls.button("issue-template-cancel", "Cancel", () => this.toggle())));
  }

  issueEditor({ path, text }) {
    const { t, v, controls } = this.page;
    const refusal = v.refusal(path);
    return v_flex().w_full().max_w(860)
      .child(h_flex().w_full().min_h(30).mb(4).items_center().text_color(t.muted)
        .child(mono(div().id("template-path").flex_1().min_w(0).text_size(13.5)).child(path))
        .child(controls.button("template-delete", "Delete template", () => v.setText(path, null))))
      .child(controls.lines(`template-${path}`, { value: v.draft.get(path)?.text ?? text, isCode: true, live: true, rows: 1, grows: null, height: this.height(), commit: next => { v.setText(path, next); } }))
      .when(refusal !== null, el => el.child(div().mt(6).text_color(t.red_text).child(refusal ?? "")));
  }

  height() {
    return Math.max(300, this.page.height - 250);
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
    const height = name === "comment-signature" ? SHORT : this.height();
    const { placeholders } = shipped().templates.find(template => template.name === name);
    const notes = [error, v.refusal(path)].filter(Boolean);
    return v_flex().w_full().max_w(860)
      .child(h_flex().w_full().min_h(30).items_center().text_color(t.muted)
        .child(isOwn ? mono(div().id("template-path").flex_1().min_w(0).text_size(13.5)).child(path) : div().flex_1().child(SOURCES[source]))
        .when(isOwn, el => el.child(controls.iconButton("template-reset", "reset", "Undo the edits here", () => v.setText(path, null)))))
      .child(controls.lines(`template-${path}`, { value: text, isCode: true, live: true, rows: 1, grows: null, height, commit }))
      .children(notes.map(note => div().mt(6).text_color(t.red_text).child(note)))
      .when(unfilled.length > 0, el => el.child(div().mt(8).child(controls.alert(`egregore does not fill in ${unfilled.map(braces).join(", ")}.`))))
      .when(name in HELP, el => el.child(div().mt(10).child(controls.help("template-help", HELP[name] ?? ""))))
      .when(placeholders.length > 0, el => el.child(v_flex().mt(14).children(placeholders.map(({ name, meaning }) => this.page.prompts.meaning(name, meaning)))));
  }

  draw() {
    const { v, place, ui, controls } = this.page;
    const { templates = [], issue_templates: issues = null } = v.place(place) ?? {};
    const issue = issues?.files.find(file => file.path === ui.template);
    const shown = templates.find(template => template.name === ui.template) ?? templates[0];
    if (!shown) return [];
    const choice = (id, name) => controls.choice(`template-${id}`, name, id === (issue?.path ?? shown.name), () => { ui.template = id; });
    const choices = [...templates.map(({ name }) => choice(name, TEMPLATE_NAMES[name])), ...(issues?.files ?? []).map(({ path, name }) => choice(path, label(name)))];
    return [
      controls.picks(issues ? [...choices, controls.iconButton("new-issue-template", "plus", "Add an issue template", () => this.toggle())] : choices),
      ...(issues && this.adding ? [this.form()] : []),
      div().mt(10).child(issue ? this.issueEditor(issue) : this.editor(shown)),
    ];
  }
}
