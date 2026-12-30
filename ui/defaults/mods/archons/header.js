// The top of the page of an archon: its name, what it does now, and what you can do with it.
import { div } from "gpui-kit";
import { h_flex } from "gpui-base";
import { archons, daemon, wakeArchon } from "egregore";
import { notify, panes, run, terminals } from "herdr";
import { archonMark } from "./list.js";
import { approve, needsApproval } from "./rows.js";
import { isAwake, sessionRefusal, status, wakeRefusal } from "./states.js";
import { same } from "./values.js";

export const failed = title => error => notify({ title, body: error.message, level: "error" });

function showTerminal(address) {
  if (panes().some(pane => pane.terminal === address)) run("pane.focus", { terminal: address });
  else run("terminal.keep", { terminal: address, place: "tab" });
}

const aeonTerminal = () => terminals().find(terminal => terminal.state === "live" && terminal.labels?.["egregore.role"] === "aeon");

// Opens the session of an archon in a tab, or shows the tab that has it.
function openSession({ name, full_name }) {
  const argv = ["egregore", "archon", "attach", full_name];
  const opened = terminals().find(terminal => terminal.state === "live" && same(terminal.argv, argv));
  if (opened) showTerminal(opened.address);
  else run("tab.new", { name, argv });
}

export class Header {
  constructor(page) {
    this.page = page;
  }

  button(id, label, act, refusal) {
    const { controls } = this.page;
    if (refusal === null) return controls.button(id, label, act);
    return controls.press(id, () => {}, { title: refusal, label, isOff: true }).px(10).py(5).bg(this.page.t.raised).opacity(0.4).child(label);
  }

  buttons(archon, read) {
    if (archon.isAeon) {
      const terminal = aeonTerminal();
      return [this.button("archon-session", "Open session", () => showTerminal(terminal.address), terminal ? null : "The aeon is not running")];
    }
    if (archon.isNew) return [];
    return [
      this.button("archon-wake", "Wake now", () => { wakeArchon(archon.full_name).catch(failed(`Could not wake ${archon.name}`)); }, wakeRefusal(archon, read, daemon().polling)),
      this.button("archon-session", "Open session", () => openSession(archon), sessionRefusal(archon, read)),
    ];
  }

  alerts(archon) {
    const { controls, v } = this.page;
    if (!archon.error) return [];
    const isAsking = needsApproval(v, archon);
    return [controls.alert(archon.error, isAsking ? controls.button("archon-approve", "Approve", () => approve(v, archon)) : null)];
  }

  draw(archon) {
    const { t, v } = this.page;
    const read = archons();
    const title = h_flex().w_full().mb(18).items_center().gap(12)
      .when(!archon.isAeon, el => el.child(archonMark(t, isAwake(read, archon))))
      .child(div().text_size(30).line_height(1.1).font_semibold().child(archon.name))
      .child(div().id("archon-status").pt(8).flex_1().min_w(0).truncate().text_color(t.muted).child(archon.isAeon ? v.isAeonOn() ? "" : "Off" : status(v, archon, read, daemon().polling)))
      .children(this.buttons(archon, read));
    return [title, ...this.alerts(archon)];
  }
}
