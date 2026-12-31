Review {{number}} of your change for {{issue_id}} in {{repo}} is done. {{reviewer}} read commit {{commit}} and reports the findings below.

The findings are advice. The reviewer can be wrong or lack context, and no finding blocks the pull request. Check each one and decide what to change. Then record your decision on it:

- `egregore review answer {{issue_arg}} --finding <id> --acted-on`, once you changed the code for it
- `egregore review answer {{issue_arg}} --finding <id> --declined "<reason>"`, if you decide against it. The pull request names the finding with your reason.

{{next_step}}

{{findings}}
