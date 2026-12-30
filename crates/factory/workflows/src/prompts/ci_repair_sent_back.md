Review triage sent the change back: {{findings}}

Each name is a rule in `.agents/classifiers/review/`, with the answer that the decision model leaned to. The status that this list comes from holds at most 140 characters. If the list is cut off, run `egregore triage review {{repo}} --pr {{pr_number}} --dry-run` for all of it. If a rule is wrong about the change, say why in a comment on the pull request and end your turn without a push, and the maintainer decides.
