## Reviews so far

You take this change over from an implementing agent that is gone. Continue in its worktree and on its branch, and read its commits and uncommitted changes first. Another agent has reviewed the change, or was asked to.

{{next_step}}

The findings are advice. The reviewer can be wrong or lack context, and no finding blocks the pull request. Check each one that has no answer yet, decide what to change, and record your decision:

- `egregore review answer {{issue_arg}} --finding <id> --acted-on`, once you changed the code for it
- `egregore review answer {{issue_arg}} --finding <id> --declined "<reason>"`, if you decide against it

{{findings}}
