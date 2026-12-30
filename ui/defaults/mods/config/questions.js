// What Setup asks about a project, and what each answer changes. Draws nothing, so tests can run it alone.
//
// A question has an `id`, its `text`, whether it is open, and its `choices`: each a label and the settings it writes.
import { priorityNames } from "./settings.js";
import { same } from "./values.js";

const SOON = ["urgent", "soon", "later"];
// The settings of a project that name its priorities.
const NAMING_PRIORITIES = [["pickup", "priority"], ["snags", "repair_priority"], ["snags", "improvement_priority"], ["review", "thorough_priorities"]];
// A question about one setting, with `answers` of a label and the value it writes.
const oneSetting = (id, key, text, answers) => ({
  id, isOpen: (v, project) => !v.isSet(project, key), text: () => text, choices: () => answers.map(([label, value]) => [label, [[key, value]]]),
});

export const QUESTIONS = [
  oneSetting("tracker", ["tracker", "kind"], "Where do its issues live?", [["GitHub", "github"], ["Linear", "linear"], ["Forgejo", "forgejo"], ["GitLab", "gitlab"]]),
  {
    // egregore's own default for `pickup.assignee` is no filter, so only the project's file counts.
    id: "filter", isOpen: (v, project) => !v.hasOwn(project, ["pickup"]), text: () => "Which issues may I put in the queue?",
    choices: (v, project) => [
      ["Only the top priority", [[["pickup", "priority"], priorityNames(v, project).slice(0, 1)]]],
      ["The top two priorities", [[["pickup", "priority"], priorityNames(v, project).slice(0, 2)]]],
      ["Everything", [[["pickup", "unfiltered"], true]]],
    ],
  },
  {
    // egregore refuses `labels.priority` for Linear, which has priorities of its own.
    id: "priorities", isOpen: (v, project) => v.value(project, ["tracker", "kind"]) !== "linear" && !v.isSet(project, ["labels", "priority"]),
    text: (v, project) => `Your priorities are ${priorityNames(v, project).join(", ")}. Keep them?`,
    choices: (v, project) => [["Keep them", priorityNames(v, project)], ["Urgent, soon, later", SOON]]
      .map(([label, names]) => [label, [[["labels", "priority"], names], ...renamed(v, project, names)]]),
  },
  oneSetting("spec", ["spec", "enabled"], "Should an agent write a spec before anyone writes code?", [["Yes", true], ["No", false]]),
  oneSetting("merging", ["review", "auto_merge"], "When a change passes review triage, should I merge it?", [["Squash it", "squash"], ["Leave it to me", "off"]]),
  oneSetting("snags", ["snags", "target"], "When an agent hits a snag about this project, where should it go?", [["This project", "tracker"], ["Keep it here", "ledger"]]),
];

// Gives the settings that the project sets the names at the same positions in `names`, and the last one for a position past
// the end. egregore refuses most of them with a name that is not a priority, and the others would match no issue.
function renamed(v, project, names) {
  // egregore reads `review.thorough_priorities` without regard to case or the spaces around a name.
  const plain = name => name.trim().toLowerCase();
  const old = priorityNames(v, project).map(plain);
  const rename = name => old.includes(plain(name)) ? names[old.indexOf(plain(name))] ?? names.at(-1) : name;
  return NAMING_PRIORITIES.map(key => [key, v.read(project, key)]).filter(([, { own }]) => own)
    .map(([key, { value }]) => [key, Array.isArray(value) ? [...new Set(value.map(rename))] : rename(value)]);
}

export const openQuestions = (v, project) => QUESTIONS.filter(question => question.isOpen(v, project));

// The answers in `said` whose question is closed by the value that the answer gave its setting.
export function standing(v, project, said) {
  const open = openQuestions(v, project).map(({ id }) => id);
  return said.filter(({ id, key, value }) => !open.includes(id) && same(v.value(project, key), value));
}

// Drafts the changes of the choice at `index`. Returns the answers in `said` that still stand and then this one, each with
// the question and the answer as they were shown.
export function answer(v, project, question, index, said) {
  const [label, changes] = question.choices(v, project)[index];
  const given = [...standing(v, project, said), { id: question.id, text: question.text(v, project), label, key: changes[0][0] }];
  for (const [key, value] of changes) v.set(project, key, value);
  // An answer can rename the priorities that an earlier one chose, so read the value of every one.
  return given.map(one => ({ ...one, value: v.value(project, one.key) }));
}

// The open questions as `egregore config propose --questions` takes them.
export const asked = (v, project) => openQuestions(v, project)
  .map(question => ({ id: question.id, question: question.text(v, project), answers: question.choices(v, project).map(([label]) => label) }));

// Why `egregore config propose` failed: the last error of what it wrote to stderr, without the kind of the error.
export function failureReason({ code, stderr }) {
  const [, reason] = stderr.match(/^Error: (?:[\w ]+ error: )?([^]+)/m) ?? [];
  return (reason ?? stderr).trim() || `egregore ended with exit code ${code}.`;
}
