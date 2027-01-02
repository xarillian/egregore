// The queries of the page: each is asked once, one after another, and its answer is kept until it is asked again.
import { queryMetrics } from "egregore";

const MOST_KEPT = 100;

const keyOf = ({ sql, since, project }) => JSON.stringify([sql, since ?? null, project ?? null]);
// The first line of what `error` says, without the function that the window names before it.
export const reasonOf = error => String(error.message).split("\n")[0].replace(/^`[\w.]+`: /, "");

export class Queries {
  constructor(ask = queryMetrics) {
    this.ask = ask;
    this.answers = new Map();
    // The keys of the answers to ask for again. An answer stays the same object until another one takes its place.
    this.stale = new Set();
    this.wanted = [];
    // The key of the query that the daemon has.
    this.asking = null;
  }

  // The last answer to `query`, `{ error }` when it failed, or null before the first.
  get(query) {
    return this.answers.get(keyOf(query)) ?? null;
  }

  get hasErrors() {
    return [...this.answers.values()].some(({ error }) => error !== undefined);
  }

  // Whether the answer to `query` is known and not to be asked for again.
  isFresh(query) {
    const key = keyOf(query);
    return this.answers.has(key) && !this.stale.has(key);
  }

  // Sets what the page needs now, in this order. What it no longer needs and nobody asked yet is dropped.
  want(queries) {
    const needed = new Map(queries.map(query => [keyOf(query), query]));
    this.wanted = [...needed].filter(([key, query]) => key !== this.asking && !this.isFresh(query)).map(([, query]) => query);
    if (this.answers.size > MOST_KEPT) this.dropAllBut(needed);
  }

  dropAllBut(needed) {
    for (const key of this.answers.keys()) if (!needed.has(key)) this.answers.delete(key);
  }

  // Asks for every answer again, and keeps the old ones until then.
  refresh() {
    this.stale = new Set(this.answers.keys());
  }

  // Asks again for the answers that failed, because a change by the person can need them.
  retry() {
    for (const [key, { error }] of this.answers) if (error !== undefined) this.stale.add(key);
  }

  // Asks for what is wanted, one query at a time. Calls `answered` after each new answer, which can want more.
  async run(answered) {
    if (this.asking !== null) return;
    try {
      while (this.wanted.length) {
        const query = this.wanted.shift();
        this.asking = keyOf(query);
        if (this.keep(this.asking, await this.answerTo(query))) answered();
      }
    } finally {
      this.asking = null;
    }
  }

  async answerTo({ sql, since, project }) {
    try {
      const { columns, rows, cut_short } = await this.ask(sql, { ...(since ? { since } : {}), ...(project ? { project } : {}) });
      return { columns, rows, cut_short };
    } catch (error) {
      return { error: reasonOf(error) };
    }
  }

  // Returns whether `answer` differs from the last one.
  keep(key, answer) {
    this.stale.delete(key);
    if (JSON.stringify(this.answers.get(key)) === JSON.stringify(answer)) return false;
    this.answers.set(key, answer);
    return true;
  }
}
