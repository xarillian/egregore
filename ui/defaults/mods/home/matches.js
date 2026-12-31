// What the tracker says of a project's open issues, and of how many pass a filter that need not be saved.
import { countPassingPickup, pickupChoices } from "egregore";
import { hasFilter, matchText } from "./pickup.js";

export class Matches {
  constructor() {
    this.key = null;
    // What the panel shows now, and the last of it that was counted.
    this.wanted = null;
    this.counted = null;
    // What the open issues of `wanted.project` offer, or null until the tracker says.
    this.choices = null;
    this.choicesError = null;
    this.passing = null;
    this.countError = null;
  }

  // Asks about `pickup` of `project`, unless it asked that last. Asks for the choices again when the project changes, and
  // when the daemon starts or stops.
  ask(project, pickup, isRunning, cx) {
    const source = JSON.stringify([project, isRunning]);
    const key = `${source}\n${JSON.stringify(pickup)}`;
    if (key === this.key) return;
    this.key = key;
    if (project !== this.wanted?.project) this.choices = this.passing = this.countError = null;
    this.wanted = { project, pickup };
    if (source !== this.source) this.readChoices(source, project, cx);
    this.count(cx);
  }

  // Asks everything again when the panel opens next. What was said of the project stays until then.
  forget() {
    this.key = this.source = null;
  }

  readChoices(source, project, cx) {
    this.source = source;
    this.choicesError = null;
    cx.spawn(async (cx) => {
      let [choices, error] = [null, null];
      try {
        choices = await pickupChoices(project);
      } catch (refused) {
        error = refused.message;
      }
      if (source !== this.source) return;
      this.choices = choices;
      this.choicesError = error;
      cx.notify();
    });
  }

  // One count is out at a time, and the filter at its answer is the next one, so typing does not start a search for each
  // change.
  count(cx) {
    if (this.isCounting) return;
    this.isCounting = true;
    cx.spawn(async (cx) => {
      while (this.counted !== this.wanted) {
        const asked = this.wanted;
        const answer = await this.passingOf(asked);
        this.counted = asked;
        if (asked === this.wanted) Object.assign(this, answer);
        cx.notify();
      }
      this.isCounting = false;
    });
  }

  async passingOf({ project, pickup }) {
    if (!hasFilter(pickup)) return { passing: null, countError: null };
    try {
      return { passing: await countPassingPickup(project, pickup), countError: null };
    } catch (error) {
      return { passing: null, countError: error.message };
    }
  }

  // What the panel says of the count, and whether a newer one is on its way.
  shown() {
    const isPending = this.counted !== this.wanted;
    const error = isPending ? null : this.countError ?? this.choicesError;
    if (error) return { text: error, isPending: false };
    if (this.passing === null || !this.choices) return { text: "Counting issues…", isPending: true };
    return { text: matchText(this.choices.open, this.passing), isPending };
  }
}
