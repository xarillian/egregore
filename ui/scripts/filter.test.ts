import { expect, test } from "bun:test";
import {
  assignees, everything, exampleOf, flipped, hasFilter, KEYS, labelsLeft, leftToAdd, matchText, people, shownRows, withAssignee, withKey,
} from "../defaults/mods/home/pickup.js";
import { load, schema } from "./test-support";

const keysOf = (conditions: { key: string }[]) => conditions.map(({ key }) => key);

test("the panel edits every setting of a pickup filter and no other", async () => {
  const settings = [...await schema("manifest")].filter(key => key.startsWith("pickup."));

  expect(KEYS.map(key => `pickup.${key}`).sort()).toEqual(settings.sort());
});

test("a condition has a row while it is in use, and Priority always has one", () => {
  expect(keysOf(shownRows({}, "github", null))).toEqual(["priority"]);
  expect(keysOf(shownRows({ raw: "x", labels: ["agent"] }, "github", null))).toEqual(["priority", "labels", "raw"]);
});

test("a condition that was just added has a row before it has a value, and leaves the menu", () => {
  expect(keysOf(shownRows({}, "github", "creator"))).toEqual(["priority", "creator"]);
  expect(keysOf(leftToAdd({}, "github", "creator"))).not.toContain("creator");
});

test("every condition is either in a row or in the menu", () => {
  for (const tracker of ["github", "linear", "gitlab", "forgejo"]) for (const added of [null, "raw"]) {
    const pickup = { labels: ["agent"], assignee: ["alice"] };
    const all = keysOf([...shownRows(pickup, tracker, added), ...leftToAdd(pickup, tracker, added)]);
    const taken = KEYS.filter(key => key !== "unfiltered" && (["github", "linear"].includes(tracker) || !["status", "project"].includes(key)));
    expect(all.sort()).toEqual(taken.sort());
  }
});

test("everything leaves only who an issue is assigned to", () => {
  const on = everything({ labels: ["agent"], assignee: ["alice"] }, true);

  expect(on).toEqual({ assignee: ["alice"], unfiltered: true });
  expect(keysOf(shownRows(on, "github", null))).toEqual(["assignee"]);
  expect(keysOf(leftToAdd({ unfiltered: true }, "github", null))).toEqual(["assignee"]);
  expect(everything(on, false)).toEqual({ assignee: ["alice"] });
  expect(everything({ unfiltered: true }, false)).toEqual({});
});

test("everything turned off again brings back the conditions from before, with the assignees as they are now", () => {
  const before = { labels: ["agent"], priority: ["p0"], assignee: ["alice"] };
  const on = everything(before, true);

  expect(everything(on, false, before)).toEqual(before);
  expect(everything({ ...on, assignee: ["bob"] }, false, before)).toEqual({ ...before, assignee: ["bob"] });
  expect(everything({ unfiltered: true }, false, before)).toEqual({ labels: ["agent"], priority: ["p0"] });
});

test("each tracker that takes a search or a project has an example of its own", () => {
  const examples = ["github", "gitlab", "forgejo", "linear"].map(tracker => exampleOf("raw", tracker));

  expect(new Set(examples).size).toBe(4);
  expect(examples).not.toContain("");
  expect(["github", "linear"].map(tracker => exampleOf("project", tracker))).toEqual(["owner/number", "Project name"]);
});

test("a condition with an empty value is no condition", () => {
  for (const empty of [null, false, "", []]) expect(withKey({ raw: "x", creator: "bob" }, "raw", empty)).toEqual({ creator: "bob" });
});

test("an item taken out of a list and put back gives the list of the file", () => {
  const saved = ["p2", "p0", "p1"];

  for (const item of saved) expect(flipped(flipped(saved, item, saved), item, saved)).toEqual(saved);
  expect(flipped(["p0"], "p1")).toEqual(["p0", "p1"]);
});

test("an assignee turned off and on again leaves the table as the file has it, with and without the key", () => {
  for (const saved of [{ raw: "x" }, { raw: "x", assignee: ["@none", "@daemon", "@maintainer"] }]) {
    const off = withAssignee(saved, flipped(assignees(saved), "@none", (saved as any).assignee), saved);
    const on = withAssignee(off, flipped(assignees(off), "@none", (saved as any).assignee), saved);

    expect(assignees(off)).not.toContain("@none");
    expect(on).toEqual(saved);
  }
});

test("a user that the file names stands after the three that can always be picked", () => {
  expect(people({ assignee: ["alice", "@none"] }).map(({ name }) => name)).toEqual(["egregore", "You", "Nobody", "alice"]);
});

test("the labels to add leave out the priorities and those already in the filter", () => {
  const pickup = { labels: ["agent"], exclude_labels: ["later"] };

  expect(labelsLeft(["agent", "bug", "later", "p1"], pickup, ["p0", "p1"])).toEqual(["bug"]);
});

// The questions about a filter, each answered when the test says so.
async function asking() {
  const out: { asked: string; answer: (value: unknown) => void; refuse: (reason: string) => void }[] = [];
  const ask = (asked: string) => new Promise((resolve, reject) => out.push({ asked, answer: resolve, refuse: reason => reject(Error(reason)) }));
  const Matches = await load("home", "matches.js", "Matches", {
    pickupChoices: (project: string) => ask(`choices ${project}`),
    countPassingPickup: (project: string, pickup: object) => ask(`count ${project} ${JSON.stringify(pickup)}`),
    hasFilter, matchText,
  });
  const cx = { notify() {}, spawn: (work: (cx: unknown) => unknown) => { work(cx); } };
  const settle = () => new Promise(resolve => setTimeout(resolve, 0));
  const take = async (start: string) => {
    await settle();
    const at = out.findIndex(({ asked }) => asked.startsWith(start));
    return out.splice(at, 1)[0];
  };
  return { matches: new Matches(), cx, settle, take, out };
}

test("a count shows with the number of open issues, and stays while the next one is on its way", async () => {
  const { matches, cx, settle, take } = await asking();
  matches.ask("acme/app", { labels: ["agent"] }, true, cx);
  const before = matches.shown();
  (await take("choices")).answer({ open: 20 });
  (await take("count")).answer(8);
  await settle();
  const counted = matches.shown();

  matches.ask("acme/app", { labels: ["later"] }, true, cx);

  expect(before.isPending).toBe(true);
  expect(counted).toEqual({ text: "8 of 20 issues match", isPending: false });
  expect(matches.shown()).toEqual({ text: "8 of 20 issues match", isPending: true });
});

test("one count is out at a time, and the newest filter is counted next", async () => {
  const { matches, cx, settle, take, out } = await asking();
  for (const label of ["a", "b", "c"]) matches.ask("acme/app", { labels: [label] }, true, cx);
  (await take("choices")).answer({ open: 20 });
  const first = await take("count");
  first.answer(1);
  await settle();
  const between = matches.shown();
  const next = await take("count");
  next.answer(3);
  await settle();

  expect([first.asked, next.asked]).toEqual(['count acme/app {"labels":["a"]}', 'count acme/app {"labels":["c"]}']);
  expect(between.isPending).toBe(true);
  expect(matches.shown().text).toBe("3 of 20 issues match");
  expect(out).toEqual([]);
});

test("an answer for the project that was shown before is dropped", async () => {
  const { matches, cx, settle, take } = await asking();
  matches.ask("acme/app", { labels: ["a"] }, true, cx);
  const [choices, count] = [await take("choices"), await take("count")];

  matches.ask("acme/web", { labels: ["b"] }, true, cx);
  choices.answer({ open: 20, labels: ["of app"] });
  count.answer(1);
  await settle();

  expect(matches.choices).toBe(null);
  expect(matches.shown().text).toBe("Counting issues…");
});

test("a reason stands in place of the count, and the same filter is asked again when the daemon starts", async () => {
  const { matches, cx, settle, take, out } = await asking();
  matches.ask("acme/app", { raw: "x" }, false, cx);
  (await take("choices")).refuse("no daemon");
  (await take("count")).refuse("no daemon");
  await settle();
  const refused = matches.shown();
  matches.ask("acme/app", { raw: "x" }, false, cx);
  const again = out.length;

  matches.ask("acme/app", { raw: "x" }, true, cx);
  await settle();

  expect(refused).toEqual({ text: "no daemon", isPending: false });
  expect(again).toBe(0);
  expect(out.map(({ asked }) => asked)).toEqual(["choices acme/app", 'count acme/app {"raw":"x"}']);
});

test("a project without a filter is not counted", async () => {
  const { matches, cx, settle, out } = await asking();

  matches.ask("acme/app", {}, true, cx);
  await settle();

  expect(out.map(({ asked }) => asked)).toEqual(["choices acme/app"]);
});
