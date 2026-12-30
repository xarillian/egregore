//! `egregore prompt`: lists the prompts Egregore sends to models and prints one.

use std::io::{self, Write as _};
use std::process::ExitCode;

use clap::Subcommand;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::prompts::{PROMPTS, Prompt, Reader};

use super::listing::entry;

#[derive(Subcommand)]
pub(crate) enum PromptAction {
    /// List every prompt with who reads it, when it is sent, what it does, and its file.
    List,
    /// Print a prompt's template, with its placeholders unfilled.
    Show {
        /// Name from `egregore prompt list`.
        name: String,
    },
}

pub(crate) fn handle_prompt(action: &PromptAction) -> Result<ExitCode> {
    let text = match action {
        PromptAction::List => PROMPTS.iter().map(describe).collect::<Vec<_>>().join("\n\n"),
        PromptAction::Show { name } => template(name)?.to_owned(),
    };
    writeln!(io::stdout().lock(), "{text}")?;
    Ok(ExitCode::SUCCESS)
}

fn template(name: &str) -> Result<&'static str> {
    Prompt::named(name)
        .map(|prompt| prompt.text.trim_end())
        .ok_or_else(|| Error::Validation(format!("no prompt is called `{name}`. Run `egregore prompt list`")))
}

fn describe(prompt: &Prompt) -> String {
    let reader = match prompt.reader {
        Reader::Roles(roles) => roles.iter().map(|role| role.as_str()).collect::<Vec<_>>().join(", "),
        Reader::SessionsWithHook(hook) => format!("every session with the `{hook}` hook"),
        Reader::DecisionModel => "the model that judges classifiers and lints".to_owned(),
        Reader::SetupAgent => "the agent that proposes a project's settings on the Config page".to_owned(),
    };
    entry(
        prompt.name(),
        &[("Reader", &reader), ("When", prompt.when), ("Purpose", prompt.purpose), ("Source", prompt.source)],
    )
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::prompts::Prompt;

    use super::{describe, template};

    #[test]
    fn a_listed_prompt_names_its_readers_moment_purpose_and_file() {
        // Setup
        let nudge = Prompt::named("nudge").expect("nudge");

        // Execute
        let block = describe(nudge);

        // Assert
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines[..2], ["nudge", "  Reader:  spec, implementation"]);
        assert!(lines[2].starts_with("  When:    The stall watch"), "{block}");
        assert_eq!(lines[4], "  Source:  crates/factory/rules/src/daemon/stall/prompts/nudge.md");
    }

    #[test]
    fn showing_a_prompt_prints_its_template_and_an_unknown_name_points_at_the_list() {
        // Execute
        let shown = template("ci_repair_failed_run").expect("known prompt");
        let unknown = template("absent").expect_err("unknown prompt").to_string();

        // Assert
        assert_eq!(shown, "Failed run: {{run_url}}.");
        assert!(unknown.contains("`absent`") && unknown.contains("egregore prompt list"), "{unknown}");
    }
}
