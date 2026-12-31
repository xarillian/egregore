## Adversarial review

Another agent reviews your change before its pull request opens. `egregore pr open` refuses until the reviews have ended and every finding has an answer.

1. Commit the finished change, and leave nothing uncommitted. Run `egregore review request {{issue_arg}}`, and end your turn. egregore messages you when the review ends.
2. Check each finding of the report, decide what to change, and record your decision:
   - `egregore review answer {{issue_arg}} --finding <id> --acted-on`, once you changed the code for it
   - `egregore review answer {{issue_arg}} --finding <id> --declined "<reason>"`, if you decide against it. The pull request names the finding with your reason.
3. Do what the message says next: request another review, or open the pull request.

The findings are advice. The reviewer can be wrong or lack context, and no finding blocks the pull request.
