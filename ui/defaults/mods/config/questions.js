// What Setup asks about a project, and what each answer changes. Draws nothing, so tests can run it alone.
//
// A question has an `id`, its `text`, whether it is open, and its `choices`: each a label and the settings it writes.
import { priorityNames } from "./settings.js";

const SOON = ["urgent", "soon", "later"];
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
      .map(([label, names]) => [label, [[["labels", "priority"], names], ...movedFilter(v, project, names)]]),
  },
  oneSetting("spec", ["spec", "enabled"], "Should an agent write a spec before anyone writes code?", [["Yes", true], ["No", false]]),
  oneSetting("merging", ["review", "auto_merge"], "When a change passes review triage, should I merge it?", [["Squash it", "squash"], ["Leave it to me", "off"]]),
  oneSetting("snags", ["snags", "target"], "When an agent hits a snag about this project, where should it go?", [["This project", "tracker"], ["Keep it here", "ledger"]]),
];

// Gives the project's filter the names at the same positions in `names`, because egregore refuses a filter with other ones.
function movedFilter(v, project, names) {
  const key = ["pickup", "priority"];
  const { own, value } = v.read(project, key);
  if (!own) return [];
  const old = priorityNames(v, project);
  return [[key, value.map(name => names[old.indexOf(name)] ?? name)]];
}

export const openQuestions = (v, project) => QUESTIONS.filter(question => question.isOpen(v, project));

// Drafts the changes of the choice at `index`, and returns the question and the answer as they were shown.
export function answer(v, project, question, index) {
  const [label, changes] = question.choices(v, project)[index];
  const said = { id: question.id, text: question.text(v, project), label };
  for (const [key, value] of changes) v.set(project, key, value);
  return said;
}

// The open questions as `egregore config propose --questions` takes them.
export const asked = (v, project) => openQuestions(v, project)
  .map(question => ({ id: question.id, question: question.text(v, project), answers: question.choices(v, project).map(([label]) => label) }));

// Why `egregore config propose` failed: the last error of what it wrote to stderr, without the kind of the error.
export function failureReason({ code, stderr }) {
  const [, reason] = stderr.match(/^Error: (?:[\w ]+ error: )?([^]+)/m) ?? [];
  return (reason ?? stderr).trim() || `egregore ended with exit code ${code}.`;
}
