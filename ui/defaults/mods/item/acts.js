// The buttons that act on one issue, on its page and in its row on Home.
import { h_flex } from "gpui-base";
import { hold, pause, release, removeFromQueue, resume, start } from "egregore";
import { iconButton } from "./item.js";
import { holdShown, mainAct, moreActs } from "./work.js";

const CALLS = {
  start: { call: start, failed: "Could not start" },
  pause: { call: pause, failed: "Could not pause" },
  resume: { call: resume, failed: "Could not resume" },
  hold: { call: hold, failed: "Could not hold" },
  release: { call: release, failed: "Could not remove the hold" },
  removeFromQueue: { call: removeFromQueue, failed: "Could not remove" },
};

// Has the daemon do `action` to an issue. Only a start takes `options`.
export function act(page, { id }, { action, options }, cx) {
  const { call, failed } = CALLS[action];
  page.changeIssue(() => call(id, options), failed, cx);
}

// `place` starts the ids of the buttons, so that Home and the page of an issue can show the same issue.
export function issueActs(t, place, issue, page) {
  const { state } = page;
  const button = (name, icon, label, press, on) =>
    iconButton(t, `${place}-${name}-${issue.id}`, { from: "home", icon, label, on, state }, press);
  const main = mainAct(issue);
  const held = holdShown(issue);
  const more = moreActs(issue);
  const menu = { id: `${place}-menu-${issue.id}`, options: more, choose: (id, cx) => act(page, issue, more.find((one) => one.id === id), cx) };
  return h_flex().flex_none().ml_auto()
    .when(Boolean(main), (el) => el.child(button("act", main.icon, main.label, (cx) => act(page, issue, main, cx))))
    .when(Boolean(held), (el) => el.child(button("hold", "hold", "Hold for review", (cx) => act(page, issue, held, cx), held.isOn)))
    .when(more.length > 0, (el) => el.child(page.menu.under(t, button("menu", "dots", "More", () => {}), menu, "top_right")));
}
