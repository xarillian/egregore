// The top of the page of an archon: its name, what it does now, and what you can do with it.
import { div } from "gpui-kit";
import { h_flex, v_flex } from "gpui-base";
import { archons, daemon, openArchonTerminal, wakeArchon } from "egregore";
import { notify, panes, run, terminals } from "herdr";
import { archonMark } from "./list.js";
import { approve, needsApproval } from "./rows.js";
import { isAwake, sessionRefusal, status, terminalOf, wakeRefusal } from "./states.js";

export const failed = title => error => notify({ title, body: error.message, level: "error" });

function showTerminal(address) {
  if (panes().some(pane => pane.terminal === address)) run("pane.focus", { terminal: address });
  else run("terminal.keep", { terminal: address, place: "tab" });
}

const pollingNow = () => {
  const { running, polling } = daemon();
  return running ? polling : null;
};

const aeonTerminal = () => terminals().find(terminal => terminal.state === "live" && terminal.labels?.["egregore.role"] === "aeon");

// How long the window may take to list a terminal that the daemon has just started.
const LISTED_WITHIN = 3000;
const LOOK_EVERY = 50;

// Shows the terminal of an archon. The daemon starts it first when none is open, and it then continues the same session.
async function openSession(archon, cx) {
  const open = terminalOf(terminals(), archon);
  const address = open?.address ?? await openArchonTerminal(archon.full_name);
  for (let waited = 0; waited < LISTED_WITHIN && !terminalOf(terminals(), archon); waited += LOOK_EVERY) await cx.sleep(LOOK_EVERY);
  showTerminal(address);
}

export class Header {
  constructor(page) {
    this.page = page;
  }

  button(id, label, act, refusal) {
    const { controls } = this.page;
    return controls.button(id, label, act, refusal === null ? {} : { title: refusal, label, isOff: true });
  }

  buttons(archon, read) {
    if (archon.isAeon) {
      const terminal = aeonTerminal();
      return [this.button("archon-session", "Open session", () => showTerminal(terminal.address), terminal ? null : "The aeon is not running")];
    }
    if (archon.isNew) return [];
    const refusal = terminalOf(read.terminals, archon) ? null : sessionRefusal(archon, read);
    const open = cx => cx.spawn(cx => openSession(archon, cx).catch(failed(`Could not open the session of ${archon.name}`)));
    return [
      this.button("archon-wake", "Wake now", () => { wakeArchon(archon.full_name).catch(failed(`Could not wake ${archon.name}`)); }, wakeRefusal(archon, read, pollingNow())),
      this.button("archon-session", "Open session", open, refusal),
    ];
  }

  // What is wrong with the archon, and below it the button that corrects it.
  alert(text, id, label, act) {
    const { controls } = this.page;
    return v_flex().w_full().mb(10).items_start().child(controls.alert(text)).child(controls.button(id, label, act));
  }

  alerts(archon) {
    const { controls, v } = this.page;
    if (!archon.error) {
      if (archon.isAeon || !v.isPromptUnused(archon)) return [];
      return [this.alert(`The archon does not read ${archon.prompt.path}, because its settings name no prompt.`, "archon-use-prompt", "Use it", () => v.namePrompt(archon))];
    }
    if (!needsApproval(v, archon)) return [controls.alert(archon.error)];
    return [this.alert(archon.error, "archon-approve", "Approve", () => approve(v, archon))];
  }

  draw(archon) {
    const { t, v } = this.page;
    const read = { ...archons(), terminals: terminals() };
    const title = h_flex().w_full().mb(18).items_center().gap(12)
      .when(!archon.isAeon, el => el.child(archonMark(t, isAwake(read, archon))))
      .child(div().text_size(30).line_height(1.1).font_semibold().child(archon.name))
      .child(div().id("archon-status").pt(8).flex_1().min_w(0).truncate().text_color(t.muted).child(archon.isAeon ? v.isAeonOn() ? "" : "Off" : status(archon, read, pollingNow())))
      .children(this.buttons(archon, read));
    return [title, ...this.alerts(archon)];
  }
}
