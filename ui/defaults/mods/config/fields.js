// The page's text boxes. The window makes a text box outside `render`, so a box that `render` asks for the first time
// appears one draw later.
import { InputState, TextareaState } from "gpui-base";

export class Fields {
  constructor(page) {
    this.page = page;
    this.boxes = new Map();
    this.asked = new Map();
  }

  // Returns the state of the box `id`, or null until it is made. `spec` has the `value` to show, and `commit(text)`,
  // which gets the text on Enter and when the box loses the keyboard. With `live` it gets the text of each key press too.
  // With `adds` it gets the text on Enter alone.
  ask(id, spec) {
    this.asked.set(id, spec);
    const box = this.boxes.get(id);
    if (box) box.spec = spec;
    // A text that was refused is in its box again, and Enter must send it as it is.
    if (box && spec.adds && spec.value && box.text === spec.value) box.isTyping = true;
    return box?.state ?? null;
  }

  // What the box `id` holds now, or null before it is made.
  typed(id) {
    return this.boxes.get(id)?.text ?? null;
  }

  begin() {
    this.asked = new Map();
  }

  // Runs `work` after each draw that asks for it, because a draw may start no task itself.
  listen(cx, work) {
    cx.spawn(async cx => {
      for (;;) {
        await new Promise(resolve => { this.wake = resolve; });
        work(cx);
      }
    });
  }

  // Makes, fills, and frees boxes after a draw, as what it asked for says.
  finish(cx) {
    const missing = [...this.asked.keys()].filter(id => !this.boxes.has(id));
    const stale = [...this.boxes].filter(([id, box]) => this.asked.has(id) && this.isStale(box));
    const unused = [...this.boxes.keys()].filter(id => !this.asked.has(id));
    const unfitted = [...this.boxes.values()].filter(box => !box.isFitted);
    if (!missing.length && !stale.length && !unused.length && !unfitted.length) return;
    for (const box of unfitted) this.fit(box);
    for (const id of unused) this.free(id);
    for (const [, box] of stale) this.fill(box);
    for (const id of missing) this.make(id);
    cx.notify();
  }

  isStale(box) {
    return !box.isTyping && box.text !== box.spec.value;
  }

  free(id) {
    this.boxes.get(id)?.state.release();
    this.boxes.delete(id);
  }

  fill(box) {
    box.text = box.spec.value;
    box.state.set_value(box.text);
  }

  // The window knows how many rows a text takes only after it drew the text once.
  fit(box) {
    box.isFitted = true;
    box.state.set_auto_grow(box.spec.rows, box.spec.grows);
  }

  make(id) {
    const spec = this.asked.get(id);
    const options = { value: spec.value, placeholder: spec.placeholder ?? "" };
    const state = spec.rows ? TextareaState.new({ ...options, rows: spec.rows }) : InputState.new(options);
    const box = { state, spec, text: spec.value, isTyping: false, isFitted: !spec.grows };
    state.on("change", (_e, cx) => this.type(box, cx));
    state.on("blur", (_e, cx) => { if (!box.spec.adds) this.settle(box, cx); });
    if (!spec.rows) state.on("submit", (_e, cx) => this.settle(box, cx));
    this.boxes.set(id, box);
  }

  type(box, cx) {
    const text = box.state.value();
    if (text === box.text) return;
    box.text = text;
    box.isTyping = true;
    if (box.spec.live) this.commit(box, cx);
  }

  settle(box, cx) {
    if (!box.isTyping) return;
    box.isTyping = false;
    if (!box.spec.live) this.commit(box, cx);
    cx.notify();
  }

  commit(box, cx) {
    this.page.act(() => box.spec.commit(box.text, cx), cx);
  }

  // Commits what is typed and not yet taken, before a press of a button acts on it.
  settleAll(cx) {
    for (const box of this.boxes.values()) if (!box.spec.adds) this.settle(box, cx);
  }

  // Adds what the box `id` holds, as Enter in it does.
  submit(id, cx) {
    const box = this.boxes.get(id);
    if (box) this.settle(box, cx);
  }
}
