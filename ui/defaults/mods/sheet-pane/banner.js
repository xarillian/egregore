// The name of egregore over the aeon's session, with its bands at five degrees.
// Each shape is one file, so that the theme can color it. All are drawn at
// their own size and clipped at the right, never scaled.
import { div, svg } from "gpui-kit";
import { pages } from "egregore";
import { terminals } from "herdr";

const layer = (name, color) => svg(`mods/sheet-pane/banner/${name}.svg`).absolute().top(0).left(0).w(3000).h(118).text_color(color);

export function banner(t) {
  // Yellow: the daemon runs. Red: something waits for the person.
  const daemon = terminals().some(x => x.state === "live" && x.labels?.["egregore.role"] === "daemon");
  const waiting = pages().some(page => page.count > 0);
  return div().size_full().relative().overflow_hidden()
    .child(layer("ink", t.foreground))
    .when(waiting, el => el.child(layer("red", t.red)))
    .when(daemon, el => el.child(layer("yellow", t.yellow)))
    .child(layer("blue", t.blue))
    .child(layer("name", t.foreground));
}
