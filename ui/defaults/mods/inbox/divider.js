// A divider that a drag moves, between two parts of a page.
import { div } from "gpui-kit";
import { settings, theme } from "herdr";

// How wide the strip is that takes the mouse. The line itself is the border of the part.
const GRIP = 8;
const LEAST = 180;

const zoomed = (length) => length / (settings().zoom || 1);

export class Divider {
  // The part it sizes is at the `side` of the page: "left", "right", "top" or "bottom". A drag leaves the part `least` px,
  // and what is beside it `rest` px. `id` also names the size in the mod's localStorage.
  constructor(id, side, { least = LEAST, rest = LEAST } = {}) {
    Object.assign(this, { id, side, least, rest });
    this.isAcross = side === "left" || side === "right";
    this.outward = side === "left" || side === "top" ? 1 : -1;
    this.key = `divider.${id}`;
    this.dragged = Number(localStorage.getItem(this.key)) || null;
    this.drag = null;
  }

  get isMoved() {
    return this.dragged !== null;
  }

  // Returns the length of the part in a page that is `room` px long: what a drag gave it, else `usual`.
  size(usual, room) {
    this.room = room;
    return this.length = this.isMoved ? this.fit(this.dragged) : usual;
  }

  fit(length) {
    return Math.round(Math.max(this.least, Math.min(length, this.room - this.rest)));
  }

  along({ position }) {
    return zoomed(this.isAcross ? position.x : position.y);
  }

  press(event, cx) {
    cx.stop_propagation();
    if (event.click_count === 2) this.reset();
    else this.drag = { from: this.along(event), length: this.length };
    cx.notify();
  }

  move(event, cx) {
    if (!this.drag) return;
    if (event.pressed_button !== "left") return this.drop(cx);
    this.dragged = this.fit(this.drag.length + this.outward * (this.along(event) - this.drag.from));
    cx.notify();
  }

  drop(cx) {
    this.drag = null;
    if (this.isMoved) localStorage.setItem(this.key, String(this.dragged));
    cx.notify();
  }

  // Gives the part its usual length again.
  reset() {
    this.drag = null;
    this.dragged = null;
    localStorage.removeItem(this.key);
  }

  // Draws the strip over the inner edge of the part. Its parent is `relative()`, starts at the same `side`, and has the
  // strip as its last child, so that nothing covers it. Call `size` first.
  draw() {
    const t = theme();
    const strip = div().id(`divider-${this.id}`).absolute()[this.side](this.length - GRIP / 2)
      .hover((s) => s.bg(t.selection)).when(this.drag !== null, (el) => el.bg(t.selection));
    return (this.isAcross ? strip.top(0).h_full().w(GRIP).cursor_col_resize() : strip.left(0).w_full().h(GRIP).cursor_row_resize())
      .on_mouse_down("left", (event, cx) => this.press(event, cx))
      .on_mouse_up("left", (_event, cx) => this.drag && this.drop(cx))
      .on_window_mouse_move((event, cx) => this.move(event, cx));
  }
}
