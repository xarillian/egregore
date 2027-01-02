// What every place that edits config files has: the draft with its bar, and the text boxes.
import { ScrollHandle } from "gpui-base";
import { shared, theme } from "herdr";
import { configPlaces, configRevision } from "egregore";
import { Controls, readFont } from "./controls.js";
import { Fields } from "./fields.js";
import { SaveBar } from "./savebar.js";
import { Values } from "./values.js";

// Gives a class the draft. The class sets `handle` and `height`, calls `startDrafting` once, calls
// `beginDraw` at the start of each draw, and wakes `fields` at its end.
export const drafting = Base => class extends Base {
  startDrafting(cx) {
    this.v = new Values();
    this.fields = new Fields(this);
    this.controls = new Controls(this);
    this.savebar = new SaveBar(this);
    this.t = theme();
    this.byKeyboard = false;
    this.menuFocus = cx.focus_handle();
    this.menuScroll = ScrollHandle.new();
    this.fields.listen(cx, cx => this.finishDraw(cx));
  }

  // Takes note of what the operator uses. A button of the draft shows its focus only to the keyboard.
  steer(device, cx) {
    const byKeyboard = device === "keyboard";
    if (byKeyboard === this.byKeyboard) return;
    this.byKeyboard = byKeyboard;
    cx.notify();
  }

  // Runs after each draw, because a draw may start no task itself.
  finishDraw(cx) {
    this.fields.finish(cx);
    if (this.isStale) this.recheck(cx);
    this.isStale = false;
  }

  // Asks again what the draft does, because the files under it changed.
  recheck(cx) {
    this.savebar.preview(cx);
  }

  shortName(project) {
    return this.v.shortName(project);
  }

  // Runs what a press does, after what is typed in a box is taken.
  press(change, cx) {
    this.fields.settleAll(cx);
    this.act(change, cx);
  }

  // Runs what can change the draft, and asks what the draft then does.
  act(change, cx) {
    const { version } = this.v;
    change(cx);
    if (this.v.version !== version) this.changed(cx);
    cx.notify();
  }

  changed(cx) {
    this.savebar.dismiss();
    this.savebar.preview(cx);
    cx.notify();
  }

  // Takes the files as they are now, when they are not as they were.
  readPlaces() {
    const revision = configRevision();
    if (revision === this.placesRead) return;
    this.placesRead = revision;
    this.v.load(configPlaces());
    this.isStale = this.v.draft.size > 0;
  }

  // Reads what a draw shows. Each `render` calls it first.
  beginDraw() {
    this.t = theme();
    readFont();
    this.readPlaces();
    this.fields.begin();
  }

  // What another part of the window asked the page to open, once for each time it asks, or null.
  takeOpen(key) {
    const open = shared(key);
    if (!open || String(open.at) === localStorage.getItem("opened")) return null;
    this.readPlaces();
    if (!this.v.live.length) return null;
    localStorage.setItem("opened", String(open.at));
    return open;
  }
};
