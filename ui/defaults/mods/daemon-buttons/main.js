// Stop, Play, and Pause for egregore's daemon, at the right end of the tab row. The button of the current state is
// filled, and so is Play while it waits for the undo time. The `undo` mod draws the bar that takes a change back.
import { View, div, svg } from "gpui-kit";
import { Button, h_flex } from "gpui-base";
import { daemon, setDaemon } from "egregore";
import { checking, layout, nextCommand, notify, theme } from "herdr";

const BUTTONS = [
  { name: "stop", state: "stopped", label: "Stop: egregore changes nothing, and asks all agents to stop" },
  { name: "play", state: "polling", label: "Play: egregore works, and stopped agents continue" },
  { name: "pause", state: "paused", label: "Pause: egregore changes nothing, and running agents finish their work" },
];

function finishing(count) {
  return `Stop: ${count === 1 ? "1 agent is finishing its step" : `${count} agents are finishing their step`}`;
}

// The state to fill, or null without a daemon.
function shownState(read) {
  if (!read.running) return null;
  return read.change?.to === "polling" ? "polling" : read.polling;
}

function change(state) {
  if (shownState(daemon()) === state) return;
  setDaemon(state).catch((error) =>
    notify({ title: "Could not change the daemon", body: error.message, level: "error" }),
  );
}

function windowButtonsShown(node = layout()) {
  if (node?.id === "window-buttons") return !node.hidden;
  return (node?.children ?? []).some((child) => windowButtonsShown(child));
}

export default class DaemonButtons extends View {
  init(_props, cx) {
    if (!checking()) this.listenForCommands(cx);
  }

  // The palette's entries in mod.json.
  listenForCommands(cx) {
    cx.spawn(async () => {
      for (;;) {
        const command = await nextCommand();
        const button = BUTTONS.find(({ name }) => name === command);
        if (button) change(button.state);
      }
    });
  }

  button(t, { name, state, label }, on, count) {
    const text = count ? finishing(count) : label;
    return Button.new(`daemon-${name}`)
      .h(32)
      .min_w(36)
      .px(9)
      .gap(5)
      .flex_none()
      .flex()
      .items_center()
      .justify_center()
      .cursor_pointer()
      .text_color(on ? t.solid_foreground : t.foreground)
      .when(on, (el) => el.bg(t.solid))
      .hover((s) => s.bg(on ? t.solid : t.hover))
      .focus((s) => s.border(2).border_color(t.ring))
      .accessibility_label(on ? `${text}. On.` : text)
      .tooltip(text)
      // A press that reaches the row drags the window.
      .on_mouse_down("left", (_e, cx) => cx.stop_propagation())
      .on_click(() => change(state))
      .child(svg(`mods/daemon-buttons/${name}.svg`).size(18).flex_none())
      .when(count > 0, (el) => el.child(div().text_size(13).child(String(count))));
  }

  render() {
    const t = theme();
    const read = daemon();
    const shown = shownState(read);
    const stopping = read.running ? read.stopping : 0;
    return h_flex()
      .id("daemon-buttons")
      .size_full()
      .items_center()
      .justify_end()
      .pr(windowButtonsShown() ? 0 : 14)
      .children(
        BUTTONS.map((button) =>
          this.button(t, button, button.state === shown, button.name === "stop" ? stopping : 0),
        ),
      );
  }
}
