// The Setup panel: asks one question at a time about what a project has not set, and marks what an agent proposes.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { checking, exec } from "herdr";
import { icon, mark } from "./controls.js";
import { answer, asked, failureReason, openQuestions } from "./questions.js";

const WIDTH = 300;
// The panel is below the settings on a page narrower than this: a window of 1180 pixels with its sidebar of 252.
const BESIDE = 1180 - 252;
// `egregore config propose` gives up before this, and says why.
const PROPOSE_TIMEOUT = 300000;

export class Setup {
  constructor(page) {
    this.page = page;
    // The project that the panel is open for.
    this.project = null;
    // By project: the answers given, and what the agent proposes, as `{ isReading }`, `{ proposals }` or `{ failure }`.
    this.said = new Map();
    this.proposed = new Map();
  }

  isShown() {
    return this.project !== null && this.project === this.page.place;
  }

  isBeside() {
    return this.page.width >= BESIDE;
  }

  // The width that the panel takes from the settings.
  widthBeside() {
    return this.isShown() && this.isBeside() ? WIDTH : 0;
  }

  open(project, cx) {
    this.project = project;
    this.propose(cx);
  }

  close() {
    this.project = null;
  }

  // Has an agent read the project and propose answers, once for each project while the page is open. A run that failed
  // starts again the next time the panel opens.
  propose(cx) {
    const { project, page: { v } } = this;
    const questions = v.isRead(project) ? asked(v, project) : [];
    if (checking() || !questions.length || (this.proposed.has(project) && !this.proposed.get(project).failure)) return;
    this.proposed.set(project, { isReading: true });
    const { root } = v.place(project);
    cx.spawn(async cx => {
      let result;
      try {
        const done = await exec("egregore", ["config", "propose", root, "--questions", JSON.stringify(questions)], { cwd: root, timeout: PROPOSE_TIMEOUT });
        result = done.code === 0 ? JSON.parse(done.stdout) : { failure: failureReason(done) };
      } catch (error) {
        result = { failure: error.message };
      }
      this.proposed.set(project, result);
      cx.notify();
    });
  }

  answer(question, index) {
    const { project, page: { v } } = this;
    const said = (this.said.get(project) ?? []).filter(({ id }) => id !== question.id);
    this.said.set(project, [...said, answer(v, project, question, index)]);
  }

  navButton() {
    const { page: { t, controls, place } } = this;
    const on = this.isShown();
    return controls.press("config-setup", cx => on ? this.close() : this.open(place, cx)).w_full().pl(12).pr(14).py(7).flex().items_center().gap(12)
      .border_t_1().border_color(t.border).aria_selected(on).when(on, el => el.bg(t.solid).text_color(t.solid_foreground)).when(!on, el => el.hover(s => s.bg(t.hover)))
      .child(icon("chat")).child(div().flex_1().child("Setup"));
  }

  startButton() {
    const { controls, place } = this.page;
    return controls.button("setup-start", "Set it up", cx => this.open(place, cx));
  }

  draw() {
    const { project, page: { t, v, controls, height } } = this;
    const isRead = v.isRead(project);
    const open = isRead ? openQuestions(v, project) : [];
    const isAnswered = ({ id }) => !open.some(question => question.id === id);
    const said = (this.said.get(project) ?? []).filter(isAnswered).flatMap(({ text, label }) => [
      div().w_full().child(text), div().w_full().pl(12).border_l_3().border_color(t.yellow).font_semibold().child(label),
    ]);
    const end = !isRead ? "egregore cannot read this project's file. Correct it first." : v.draft.size ? "That is everything. Save when you are happy with it." : "Nothing left to set up.";
    return v_flex().id("setup").role("complementary").accessibility_label("Setup").flex_none().p(16).overflow_y_scroll()
      .when(this.isBeside(), el => el.w(WIDTH).h_full().border_l_1().border_color(t.border))
      .when(!this.isBeside(), el => el.w_full().max_h(Math.round(height * 0.45)).border_t_2().border_color(t.foreground))
      .child(h_flex().w_full().items_center().justify_between().child(div().text_size(18).font_semibold().child("Setup"))
        .child(controls.iconButton("setup-close", "x", "Close setup", () => this.close())))
      .child(v_flex().w_full().mt(12).gap(12).children(said).children(open.length ? this.question(open[0]) : [div().w_full().child(end)]));
  }

  question(question) {
    const { project, page: { t, v, controls } } = this;
    const { isReading, proposals, failure } = this.proposed.get(project) ?? {};
    const choices = question.choices(v, project);
    const proposal = proposals?.find(({ id, answer }) => id === question.id && choices.some(([label]) => label === answer));
    const choice = ([label], index) => {
      const isProposed = label === proposal?.answer;
      return controls.press(`setup-answer-${index}`, () => this.answer(question, index), { label: isProposed ? `${label}, proposed` : label })
        .w_full().px(12).py(9).flex().items_center().gap(8).bg(t.raised).hover(s => s.bg(t.hover))
        .when(isProposed, el => el.child(mark(t, "agent"))).child(div().flex_1().min_w(0).child(label));
    };
    const note = isReading ? "Reading the project…" : failure ? `No suggestions: ${failure}` : proposal?.reason;
    return [
      div().w_full().child(question.text(v, project)), v_flex().w_full().gap(6).children(choices.map(choice)),
      ...(note ? [div().id("setup-note").w_full().text_color(t.muted).child(note)] : []),
    ];
  }
}
