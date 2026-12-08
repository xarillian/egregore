//! Console layout of the daemon log: each pass is a block of indented lines under a stamped header.

use egregore_domain::daemon_log::DaemonEvent;

/// Widest a console line runs before it wraps, unless a single word is wider.
const WIDTH: usize = 100;
const BODY_INDENT: &str = "  ";
const CONTINUATION_INDENT: &str = "    ";

/// Lays out daemon events for the console, remembering whether a pass block is open.
#[derive(Debug, Default)]
pub(super) struct ConsoleLayout {
    in_pass: bool,
}

impl ConsoleLayout {
    /// Returns the console text for `event`, whose `sentences` were stamped at `stamp`.
    ///
    /// A pass start opens a block with a stamped header. Events inside the block are indented under it, one sentence per
    /// line, and the pass's end closes it with a blank line. Events outside a pass print stamped, like a header.
    pub(super) fn render(&mut self, stamp: &str, event: &DaemonEvent<'_>, sentences: &[String]) -> String {
        let opens = matches!(event, DaemonEvent::PassStarted { .. });
        let closes = matches!(event, DaemonEvent::PassFinished { .. } | DaemonEvent::PassFailed { .. });
        let lines = if self.in_pass && !opens { body(sentences) } else { header(stamp, sentences) };
        self.in_pass = opens || (self.in_pass && !closes);

        let mut text = lines.join("\n");
        text.push('\n');
        if closes {
            text.push('\n');
        }
        text
    }
}

fn header(stamp: &str, sentences: &[String]) -> Vec<String> {
    wrap(&format!("{stamp} {}", sentences.join(" ")), "")
}

fn body(sentences: &[String]) -> Vec<String> {
    sentences.iter().flat_map(|sentence| wrap(sentence, BODY_INDENT)).collect()
}

/// Breaks `text` greedily at spaces so each line fits in [`WIDTH`] columns, starting the first line at `indent` and
/// the rest at [`CONTINUATION_INDENT`].
fn wrap(text: &str, indent: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = indent.to_owned();
    let mut has_word = false;
    for word in text.split_whitespace() {
        if has_word && columns(&line) + 1 + columns(word) > WIDTH {
            lines.push(std::mem::replace(&mut line, CONTINUATION_INDENT.to_owned()));
            has_word = false;
        }
        if has_word {
            line.push(' ');
        }
        line.push_str(word);
        has_word = true;
    }
    lines.push(line);
    lines
}

fn columns(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use egregore_domain::daemon::world::{LabelChange, LabelSubject};
    use egregore_domain::daemon_log::{AgentTerminal, DaemonEvent, PassTally};
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{AgentStage, IssueId, LabelChangeKind, RepoId};

    use super::{ConsoleLayout, wrap};

    const STAMP: &str = "2026-12-08T13:35:49-06:00";

    fn render(layout: &mut ConsoleLayout, event: &DaemonEvent<'_>) -> String {
        layout.render(STAMP, event, &event.sentences(&|secs| format!("<{secs}>")))
    }

    fn green() -> RepoId {
        RepoId::parse("acme/green").expect("repo")
    }

    fn finished(outlook: &[String]) -> DaemonEvent<'_> {
        let tally = PassTally { launched: 0, repaired: 0, cleaned: 0, paused: 0, rate_limited: 0, active: 0 };
        DaemonEvent::PassFinished { tally, took_secs: 2, next_pass_at: Some(300), outlook }
    }

    #[test]
    fn a_pass_with_no_events_is_a_header_an_indented_summary_and_a_blank_line() {
        let mut layout = ConsoleLayout::default();
        let projects = [green()];

        let console = [
            render(&mut layout, &DaemonEvent::PassStarted { projects: &projects }),
            render(&mut layout, &finished(&[])),
            render(&mut layout, &DaemonEvent::PassStarted { projects: &projects }),
        ]
        .concat();

        assert_eq!(
            console,
            format!(
                "{STAMP} Pass started, polling acme/green.\n  Pass complete in 2s: 0 launched, 0 repaired, 0 cleaned, 0 \
                 paused (default branch red), 0\n    rate-limited, 0 active.\n  Next pass by <300>.\n\n{STAMP} Pass \
                 started, polling acme/green.\n"
            )
        );
    }

    #[test]
    fn actions_and_observations_sit_indented_under_their_pass_header_in_order() {
        let mut layout = ConsoleLayout::default();
        let (projects, repo) = ([green()], green());
        let change = LabelChange {
            subject: LabelSubject::Issue(IssueId::GitHub(12)),
            label: "egregore:triage".to_owned(),
            change: LabelChangeKind::Removed,
            actor: Some("github-actions[bot]".to_owned()),
        };
        let agent = AgentTerminal {
            address: "t7".to_owned(),
            name: "issue-12".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            effort: "high".to_owned(),
            branch: "egregore/issue-12".to_owned(),
        };

        let console = [
            render(&mut layout, &DaemonEvent::PassStarted { projects: &projects }),
            render(&mut layout, &DaemonEvent::LabelChanged { repo: &repo, change: &change }),
            render(
                &mut layout,
                &DaemonEvent::AgentLaunched {
                    repo: &repo,
                    issue_id: &IssueId::GitHub(12),
                    title: "Add a flag",
                    priority: Priority::P2,
                    stage: AgentStage::Implement,
                    agent: &agent,
                },
            ),
            render(&mut layout, &finished(&[])),
        ]
        .concat();

        let lines: Vec<&str> = console.lines().collect();
        assert_eq!(lines[0], format!("{STAMP} Pass started, polling acme/green."));
        assert_eq!(lines[1], "  acme/green#12: egregore:triage removed by github-actions[bot].");
        assert!(lines[2].starts_with("  Launched acme/green#12 \"Add a flag\" (p2) in terminal t7"), "{}", lines[2]);
        assert!(lines[3].starts_with("    "), "{}", lines[3]);
        assert!(lines[4].starts_with("  Pass complete in 2s"), "{}", lines[4]);
        assert_eq!(lines.last(), Some(&""));
    }

    #[test]
    fn a_long_summary_breaks_within_100_columns_with_continuations_indented_further() {
        let mut layout = ConsoleLayout::default();
        let url = format!("https://ci.example/{}", "x".repeat(120));
        let outlook = [
            format!("Queue for acme/green: {}.", ["#3 Add a flag: dispatches next pass on claude"; 4].join("; ")),
            format!("Pull requests for acme/green: #9 (egregore/issue-9): CI failed in {url}, review triage pending."),
        ];

        render(&mut layout, &DaemonEvent::PassStarted { projects: &[green()] });
        let console = render(&mut layout, &finished(&outlook));

        let lines: Vec<&str> = console.lines().filter(|line| !line.is_empty()).collect();
        assert!(lines.len() > outlook.len() + 2, "{console}");
        let holds_only_the_url = |line: &str| line.trim().trim_end_matches(',') == url;
        for line in &lines {
            assert!(line.chars().count() <= 100 || holds_only_the_url(line), "too wide: {line}");
        }
        assert!(lines.iter().any(|line| holds_only_the_url(line)), "{console}");
        assert!(lines.iter().filter(|line| line.starts_with("  ") && !line.starts_with("    ")).count() == 4);
        assert!(lines.iter().filter(|line| line.starts_with("    ")).count() >= 3);
    }

    #[test]
    fn events_outside_a_pass_print_stamped_and_unindented() {
        let mut layout = ConsoleLayout::default();
        let projects = [green()];
        render(&mut layout, &DaemonEvent::PassStarted { projects: &projects });
        render(&mut layout, &DaemonEvent::PassFailed { took_secs: 1, next_pass_at: None });

        let after = render(
            &mut layout,
            &DaemonEvent::SpecBlocked { repo: &green(), issue_id: &IssueId::GitHub(4), reason: "AC2 is unclear" },
        );

        assert_eq!(after, format!("{STAMP} Spec agent sent acme/green#4 back to under-specified: AC2 is unclear\n"));
    }

    #[test]
    fn a_line_of_exactly_100_columns_stays_whole_and_one_more_column_wraps() {
        let fits = format!("{} {}", "a".repeat(49), "b".repeat(48));
        let spills = format!("{} {}", "a".repeat(49), "b".repeat(49));

        assert_eq!(wrap(&fits, "  "), [format!("  {fits}")]);
        assert_eq!(wrap(&spills, "  "), [format!("  {}", "a".repeat(49)), format!("    {}", "b".repeat(49))]);
    }
}
