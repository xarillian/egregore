---
summary: How files marked generated in .gitattributes stay out of size counts and model input.
tags: [egregore/classification]
---
# Generated files

A file is generated when `.gitattributes` marks it `gitlab-generated` or `linguist-generated`, set bare or to `true`. GitLab collapses such files in merge request diffs and GitHub's Linguist leaves them out of language statistics, and review triage and lints set them aside too.

- **Size:** generated files do not count toward `max_diff_lines`. When a change is over the limit anyway, the hold says how many generated files it left out, such as `changes 612 code lines (840 in all), over the limit of 500 (3 generated files not counted), so the maintainer reviews it`.
- **What the model sees:** review classifiers and lints judge the diff without generated files. A note after the diff names up to 20 of them and counts the rest, so the model knows the change regenerated code.
- **What still sees them:** guardrail and protected paths and `review_rules_cmd` judge every changed file, generated or not.
- **Whose attributes:** Egregore reads `.gitattributes` from the change's merge base, never from the change, so a change cannot mark its own files generated. GitLab likewise reads them from the default branch. Reading attributes from a commit needs git 2.40 or later.
- **Nothing to judge:** a working tree that changes only generated files gives `egregore lint` nothing to judge, and it passes.

## See also

- [[Decision-model lints]]
- [[triage review]]
