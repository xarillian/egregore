#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! CLI entrypoint for egregore: workspace launcher, daemon lifecycle, and factory commands.

use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory as _, Parser, Subcommand, ValueEnum};
use egregore_factory_rules::error::Result;

mod agent_sockets;
mod approvals;
mod archon_mailbox;
mod archon_room;
mod archon_session;
mod archon_watch;
mod board_follow;
mod board_store;
mod commands;
mod credentials;
mod divining_adapter;
#[cfg(test)]
mod fake_terminals;
#[cfg(test)]
mod fake_work;
mod github_token;
mod held_secrets;
mod interface;
mod issue_command;
mod issue_control;
mod issue_desk;
mod key_desk;
mod live_machine;
mod local_models;
#[cfg(test)]
mod logged_lines;
mod memory_limit;
mod memory_pressure;
mod memory_stops;
mod metrics_viewer;
mod needed_secrets;
mod off_thread;
mod operator_bridge;
mod operator_login;
mod persistent_runner;
mod pickup_viewer;
mod projects;
mod pull_request_control;
mod repeated_failure;
mod rounds;
mod rpc;
mod snag_desk;
mod snag_filing;
mod taking;
mod transcript_desk;
mod transcript_watcher;
mod usage_desk;
mod usage_viewer;
mod usage_watcher;
mod window;
mod wiring;
mod work_viewer;
mod worktree_desk;

const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("EGREGORE_COMMIT"), ")");

/// Output format shared by CLI query commands.
#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum OutputFormat {
    Text,
    Json,
}

#[derive(Parser)]
#[command(
    name = "egregore",
    version = VERSION,
    about = "Egregore is a software factory for agent-driven development",
    long_about = "Egregore is a software factory for agent-driven development. Opens egregore's window with the paused daemon's interface and the aeon beside it, when run with no subcommand. In a terminal of that window, or without a desktop, runs the interface in this terminal."
)]
struct Cli {
    /// Path to the daemon config TOML (defaults to ~/.config/egregore/config.toml).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Path to the SQLite ledger (defaults to `$XDG_DATA_HOME/egregore/egregore.db`).
    #[arg(long)]
    ledger: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Manage the factory daemon (run, pause, stop, resume, quit).
    Daemon {
        #[command(subcommand)]
        action: commands::daemon::DaemonAction,
    },
    /// Manage archons (long-lived persistent agents), their mailboxes, alarms, briefings, muted peers, wakes, and terminals.
    Archon {
        #[command(subcommand)]
        action: commands::agent::AgentAction,
    },
    /// Show factory status, active runs, and daemon state.
    Status(commands::status::StatusArgs),
    State(commands::state::StateArgs),
    /// Draw each project's dependency graph from its tracker.
    Graph(commands::graph::GraphArgs),
    /// Rewrite configuration files that still use removed or reshaped keys, and print their schemas and keys (migrate,
    /// show, schema, explain).
    Config {
        #[command(subcommand)]
        action: commands::config::ConfigAction,
    },
    /// Ask for approvals and answers, and read and rule on the board (approval, ask, reply, post, list, show).
    Divine {
        #[command(subcommand)]
        action: commands::divine::DivineAction,
    },
    /// Manage tracked issues (create, resolve).
    Issue {
        #[command(subcommand)]
        action: commands::issue::IssueAction,
    },
    /// Manage pull or merge requests (open, merge-default).
    Pr {
        #[command(subcommand)]
        action: commands::pr::PrAction,
    },
    /// Make a worktree in a project that this archon may change (create).
    Worktree {
        #[command(subcommand)]
        action: commands::worktree::WorktreeAction,
    },
    /// Have a change reviewed by another agent before its pull request opens (request, submit, answer).
    Review {
        #[command(subcommand)]
        action: commands::review::ReviewAction,
    },
    /// Submit, review, or list design specifications.
    Spec {
        #[command(subcommand)]
        action: commands::spec::SpecAction,
    },
    /// Run deterministic and classifier triage on an issue or pull request.
    Triage {
        #[command(subcommand)]
        target: commands::triage::TriageTarget,
    },
    /// Report a snag or bug encountered while working in the factory.
    Snag(commands::snag::SnagArgs),
    /// Run commit and repository lint rules against the current branch.
    Lint(commands::lint::LintArgs),
    /// Run the project's `verify_cmd`, the checks the `stop` hook runs.
    Verify(commands::verify::VerifyArgs),
    /// Sync the egregore workflow file into a project repository.
    Sync(commands::sync::SyncArgs),
    /// Check tools, credentials, config, and repository health.
    Diagnose(commands::diagnose::DiagnoseArgs),
    /// Summarize token usage and ledger statistics.
    Tally(commands::tally::TallyArgs),
    /// Install the head of `main` over the running binary, and over an `oneironautics` or `egregore-ui` installed beside it.
    Update,
    /// List the hooks agents run (list).
    Hook {
        #[command(subcommand)]
        action: commands::hook::HookAction,
    },
    /// List the prompts agents read, or print one (list, show).
    Prompt {
        #[command(subcommand)]
        action: commands::prompt::PromptAction,
    },
    /// Print the pull request, snag, or comment signature template in use (show).
    Template {
        #[command(subcommand)]
        action: commands::template::TemplateAction,
    },
    /// Git credential helper for GitHub App installation tokens.
    #[command(hide = true)]
    Token(commands::token::TokenArgs),
}

/// Renders the full CLI help text for embedding in agent prompts.
pub(crate) fn render_cli_help() -> String {
    Cli::command().render_long_help().to_string()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            drop(writeln!(io::stderr().lock(), "Error: {err}"));
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    let Some(command) = cli.command else {
        return commands::workspace::handle_workspace(cli.config.as_deref(), cli.ledger.as_deref());
    };

    match command {
        Commands::Daemon { action } => commands::daemon::handle_daemon(action),
        Commands::Archon { action } => commands::agent::handle_agent(action),
        Commands::Status(args) => commands::status::handle_status(&args),
        Commands::State(args) => commands::state::handle_state(&args),
        Commands::Graph(args) => commands::graph::handle_graph(&args),
        Commands::Config { action } => commands::config::handle_config(action),
        Commands::Divine { action } => commands::divine::handle_divine(action),
        Commands::Issue { action } => commands::issue::handle_issue(action),
        Commands::Pr { action } => commands::pr::handle_pr(action),
        Commands::Worktree { action } => commands::worktree::handle_worktree(&action),
        Commands::Review { action } => commands::review::handle_review(action),
        Commands::Spec { action } => commands::spec::handle_spec(action),
        Commands::Triage { target } => commands::triage::handle_triage(target),
        Commands::Snag(args) => commands::snag::handle_snag(args),
        Commands::Lint(args) => Ok(commands::lint::handle_lint(&args)),
        Commands::Verify(args) => commands::verify::handle_verify(&args),
        Commands::Sync(args) => commands::sync::handle_sync(&args),
        Commands::Diagnose(args) => commands::diagnose::handle_diagnose(&args),
        Commands::Tally(args) => commands::tally::handle_tally(&args),
        Commands::Update => commands::update::handle_update(),
        Commands::Hook { action } => commands::hook::handle_hook(action),
        Commands::Prompt { action } => commands::prompt::handle_prompt(&action),
        Commands::Template { action } => commands::template::handle_template(action),
        Commands::Token(args) => commands::token::handle_token(&args),
    }
}

#[cfg(test)]
mod tests {
    use egregore_harness_env::secret_guard::{SUBCOMMANDS_THAT_POST_NOTHING, ShellVerdict, check_shell_command};

    use super::*;

    #[test]
    fn each_subcommand_that_the_secret_guard_passes_over_is_a_command() {
        // Setup
        let cli = Cli::command();

        for (group, passed_over) in SUBCOMMANDS_THAT_POST_NOTHING {
            // Execute
            let command = cli.find_subcommand(group).expect(group);

            // Assert
            let missing: Vec<&&str> =
                passed_over.iter().filter(|verb| command.find_subcommand(verb).is_none()).collect();
            assert!(missing.is_empty(), "`egregore {group}` has no {missing:?}");
            assert_eq!(passed_over.is_empty(), !command.has_subcommands(), "name the verbs of `egregore {group}`");
        }
    }

    #[test]
    fn the_secret_guard_reads_every_command_that_posts_to_a_forge_or_the_board() {
        // Setup
        let commands = [
            "egregore issue create o/r --title t --body-file b.md",
            "egregore issue resolve 3 --file c.md",
            "egregore pr open o/r --title t --body-file b.md --head fix",
            "egregore snag --kind repair summary",
            "egregore review submit 3 --file r.md",
            "egregore review answer 3 --finding 1.1 --declined reason",
            "egregore spec submit 3 --blocked reason",
            "egregore spec review 3 --deny reason",
            "egregore divine approval --file a.rs new.rs reason",
            "egregore divine ask question --why reason",
            "egregore divine post --title t --body text",
            "egregore divine record --question q --answer text",
            "egregore divine reply q-3 answer",
            "egregore divine tag thr-3 tag",
            "egregore divine verdict att-3 --verdict ack --note text",
            "egregore triage issue o/r 3",
            "egregore sync --repo o/r",
            "egregore daemon run --once",
        ];

        for command in commands {
            // Execute
            let parsed = Cli::try_parse_from(command.split(' '));
            let verdict = check_shell_command(command, None);

            // Assert
            assert!(parsed.is_ok(), "{command} is not a command");
            assert!(matches!(verdict, ShellVerdict::Scan { writes_to_forge: true, .. }), "{command} is not guarded");
        }
    }

    #[test]
    fn bare_egregore_parses_workspace_invocation() {
        // Execute
        let cli = Cli::try_parse_from(["egregore", "--config", "/tmp/c.toml", "--ledger", "/tmp/l.db"])
            .expect("bare egregore parses");

        // Assert
        assert!(cli.command.is_none());
        assert_eq!(cli.config, Some(PathBuf::from("/tmp/c.toml")));
        assert_eq!(cli.ledger, Some(PathBuf::from("/tmp/l.db")));
    }

    #[test]
    fn daemon_state_commands_parse() {
        // Setup
        let cases: &[&[&str]] = &[
            &["egregore", "daemon", "run"],
            &["egregore", "daemon", "run", "--once"],
            &["egregore", "daemon", "run", "--paused"],
            &["egregore", "daemon", "pause"],
            &["egregore", "daemon", "stop"],
            &["egregore", "daemon", "resume", "t3"],
            &["egregore", "daemon", "quit"],
        ];

        // Execute / Assert
        for args in cases {
            assert!(Cli::try_parse_from(*args).is_ok(), "failed to parse {args:?}");
        }
    }

    #[test]
    fn noun_verb_subcommands_parse() {
        // Setup
        let cases: &[&[&str]] = &[
            &["egregore", "status"],
            &["egregore", "graph", "--all", "--dir", "/tmp/graphs"],
            &["egregore", "spec", "show", "7"],
            &["egregore", "review", "request", "7"],
            &["egregore", "review", "submit", "7", "--no-findings"],
            &["egregore", "review", "answer", "7", "--finding", "1.2", "--acted-on"],
            &[
                "egregore",
                "issue",
                "create",
                "owner/repo",
                "--title",
                "Fix bug",
                "--body-file",
                "body.md",
                "--repo-path",
                ".",
            ],
            &["egregore", "pr", "open", "owner/repo", "--title", "Fix", "--body-file", "body.md", "--head", "feat/x"],
            &["egregore", "pr", "merge-default", "abc1234", "--repo-path", "."],
            &["egregore", "snag", "--kind", "repair", "--repo-path", ".", "bug"],
            &["egregore", "verify"],
            &["egregore", "hook", "list"],
            &["egregore", "hook", "pi", "stop"],
            &["egregore", "hook", "claude", "guard", "{}", "--file", "src/lib.rs"],
            &["egregore", "prompt", "show", "nudge"],
            &["egregore", "template", "show", "pull-request", "--repo-path", "."],
            &["egregore", "archon", "list"],
            &["egregore", "archon", "status", "herald"],
            &[
                "egregore",
                "archon",
                "enqueue",
                "herald",
                "--source",
                "sensor",
                "--dedupe-key",
                "k1",
                "--priority",
                "waking",
                "hello",
            ],
            &["egregore", "archon", "answer", "mbx-1", "handled"],
            &["egregore", "archon", "dismiss", "mbx-2", "off-topic"],
            &["egregore", "archon", "alarm", "set", "--in", "48h", "recheck PR"],
            &["egregore", "archon", "brief", "herald", "set", "focus", "--until", "2026-12-25", "watch PR 476"],
            &["egregore", "archon", "brief", "herald", "list"],
            &["egregore", "archon", "brief", "herald", "clear", "focus"],
            &["egregore", "archon", "mute", "herald", "add", "bot-1", "noisy"],
            &["egregore", "archon", "mute", "herald", "remove", "bot-1"],
            &["egregore", "archon", "mute", "herald", "list"],
            &["egregore", "archon", "wake", "herald", "manual check"],
            &["egregore", "archon", "attach", "herald"],
            &["egregore", "archon", "tail", "herald", "--follow"],
        ];

        // Execute / Assert
        for args in cases {
            assert!(Cli::try_parse_from(*args).is_ok(), "failed to parse {args:?}");
        }
    }

    #[test]
    fn a_report_and_an_answer_each_take_exactly_one_outcome() {
        // Setup
        let cases: &[&[&str]] = &[
            &["egregore", "review", "submit", "7"],
            &["egregore", "review", "submit", "7", "--file", "r.md", "--no-findings"],
            &["egregore", "review", "answer", "7", "--finding", "1.2"],
            &["egregore", "review", "answer", "7", "--finding", "1.2", "--acted-on", "--declined", "No."],
        ];

        // Execute / Assert
        for args in cases {
            assert!(Cli::try_parse_from(*args).is_err(), "parsed {args:?}");
        }
    }

    #[test]
    fn brief_is_an_unknown_subcommand() {
        // Execute
        let refused = Cli::try_parse_from(["egregore", "brief"]).map(drop).expect_err("no such subcommand");

        // Assert
        assert_eq!(refused.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn divine_subcommands_parse() {
        // Setup
        let cases: &[&[&str]] = &[
            &[
                "egregore",
                "divine",
                "post",
                "--board",
                "acme",
                "--question",
                "Which?",
                "--option",
                "A",
                "--option",
                "B",
            ],
            &["egregore", "divine", "post", "--for", "q-1", "--question", "Which?", "--option", "A", "--option", "B"],
            &["egregore", "divine", "post", "--spec", "42", "The scope is yours to call."],
            &["egregore", "divine", "approval", "--file", "ci.yml", "/tmp/new.yml", "Run on pull requests"],
            &["egregore", "divine", "ask", "Which count?", "--why", "The criterion does not say."],
            &["egregore", "divine", "reply", "q-1", "Forks."],
            &["egregore", "divine", "list", "--ranked", "--all"],
            &["egregore", "divine", "show", "thr-1", "--format", "json"],
            &["egregore", "divine", "reply", "thr-1", "sounds good"],
            &["egregore", "divine", "verdict", "thr-1-att-1", "--verdict", "approve", "--note", "ship"],
            &["egregore", "divine", "record", "--question", "Which?", "--answer", "A"],
            &["egregore", "divine", "search", "ship"],
            &["egregore", "divine", "migrate", "--from", "/tmp/old.db", "--db", "/tmp/new.db"],
        ];

        // Execute / Assert
        for args in cases {
            assert!(Cli::try_parse_from(*args).is_ok(), "failed to parse {args:?}");
        }
    }
}
