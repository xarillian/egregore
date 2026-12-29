// The AGENTS.md and CLAUDE.md files of a project.
import { div } from "gpui-kit";
import { v_flex } from "gpui-base";

export class Documents {
  constructor(page) {
    this.page = page;
  }

  draw() {
    const { t, v, place, ui, controls } = this.page;
    const { root } = v.livePlace(place);
    const files = v.documents(place);
    const short = path => path.startsWith(`${root}/`) ? path.slice(root.length + 1) : path;
    if (!files.length) {
      return [v_flex().items_start().gap(10).child(div().text_color(t.muted).child("None yet."))
        .child(controls.button("new-document", "Create AGENTS.md", () => v.setText(`${root}/AGENTS.md`, "# ")))];
    }
    const shown = files.find(file => file.path === ui.doc) ?? files[0];
    const height = Math.max(300, this.page.height - 210);
    return [
      files.length > 1 ? controls.picks(files.map(file => controls.choice(`doc-${short(file.path)}`, short(file.path), file === shown, () => { ui.doc = file.path; })))
        : div().text_color(t.muted).child(short(shown.path)),
      div().w_full().mt(10).child(controls.lines(`document-${shown.path}`, { value: shown.text, isCode: true, live: true, rows: 20, grows: null, height,
        commit: (text, cx) => { v.setText(shown.path, text); this.page.changed(cx); } })),
      ...(v.refusal(shown.path) ? [div().mt(6).text_color(t.red_text).child(v.refusal(shown.path))] : []),
    ];
  }
}
