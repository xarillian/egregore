// The Daemon page: the terminal that egregore's daemon runs in, which prints its log.
import { View, div } from "gpui-kit";
import { Terminal } from "egregore";
import { checking, nextCommand, terminals, theme } from "herdr";

// The running daemon of this computer. The address of a terminal on another machine starts with the machine.
const daemonTerminal = () => terminals().find(({ address, state, labels }) =>
  labels?.["egregore.role"] === "daemon" && state === "live" && !address.includes("/"))?.address ?? null;

export default class Daemon extends View {
  init(_props, cx) {
    this.handle = cx.focus_handle();
    if (checking()) return;
    cx.spawn(async () => {
      for (;;) if (await nextCommand() === "focus") this.handle.focus();
    });
  }

  render() {
    const t = theme();
    const terminal = daemonTerminal();
    return div().id("daemon-log").size_full().min_h(0).px(16).py(14).bg(t.background).text_color(t.foreground).text_size(15)
      .track_focus(this.handle)
      .child(terminal
        ? Terminal.new("daemon", { terminal })
        : div().id("daemon-none").text_color(t.muted).child("No daemon runs in this window. Run `egregore` to start one."));
  }
}
