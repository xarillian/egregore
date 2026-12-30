//! Factory domain prompt section, usage-limit cooldown, and mail delivery for the `aeon` persistent agent.

use egregore_contracts::{Cooldown, PromptSection, board_name};
use egregore_factory_rules::aeon::{AEON_TERMINAL_NAME, AeonConfig, is_aeon_terminal};
use egregore_factory_rules::aeon_mail::question_letter;
use egregore_factory_rules::aeon_pause::{AeonPause, aeon_harness};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind};
use egregore_factory_rules::daemon::reconciler::{join_letters, letter_key};
use egregore_factory_rules::daemon::stall::RecordedPause;
use egregore_factory_rules::daemon::world::{HARNESS_LABEL, PassOverlay};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{Letter, TerminalInfo};
use egregore_factory_rules::template::fill;

use crate::cooldown::ended_cooldowns;
use crate::daemon::{DaemonDeps, ObservedPass};

const AEON_FACTORY_TEMPLATE: &str = include_str!("prompts/aeon_factory.md");
const AEON_WATCH_PROMPT: &str = include_str!("prompts/aeon_watch_prompt.md").trim_ascii_end();

/// Returns the factory domain [`PromptSection`] appended to the `aeon`'s standing prompt.
#[must_use]
pub fn factory_aeon_section(config: &DaemonConfig, aeon: &AeonConfig) -> PromptSection {
    let projects = if config.projects.is_empty() {
        "- (no projects configured)".to_owned()
    } else {
        config
            .projects
            .iter()
            .map(|p| format!("- `{}` at `{}`", p.repo, p.path.display()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let body =
        fill(AEON_FACTORY_TEMPLATE, &[("projects", &projects), ("watch_minutes", &aeon.watch_minutes.to_string())]);
    PromptSection { id: "factory".to_owned(), order: 10, body }
}

/// Returns the scheduled watch prompt sent to the `aeon` when the factory controller is enabled.
#[must_use]
pub const fn factory_aeon_watch_prompt() -> &'static str {
    AEON_WATCH_PROMPT
}

/// Cools down the harness of an aeon resting at its usage limit, and records the limit for the interface.
///
/// A limit with a reset time is recorded on every pass, so the cooldown comes back after a daemon restart. One without a
/// reset time is recorded once, since each pass would otherwise put off the end of its default cooldown. The first
/// pass to see a pause logs it.
///
/// A limit from before the operator ended the harness's cooldown does none of this.
///
/// # Errors
///
/// Returns an error if a ledger or swarm state read or write fails, or if writing `daemon.log` fails.
pub(crate) fn cool_down_limited_aeon(
    config: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    aeon: Option<&TerminalInfo>,
    now_epoch_secs: u64,
    overlay: &mut PassOverlay,
) -> Result<()> {
    let Some(terminal) = aeon.filter(|terminal| terminal.activity.usage_limit.is_some()) else {
        return Ok(());
    };
    let subject = AeonPause::subject(&terminal.address);
    let applied = deps.ledger.applied_effects(EffectKind::UsageLimit, &subject);
    let applied = deps.check(None, "read aeon usage limit", applied)?;
    let recorded: Vec<_> = applied.iter().filter_map(|effect| RecordedPause::parse(&effect.event)).collect();
    let ended = match aeon_harness(config, terminal) {
        Some(harness) => ended_cooldowns(deps, &harness)?,
        None => Vec::new(),
    };
    let Some(pause) = AeonPause::paused(config, terminal, &recorded, &ended, now_epoch_secs) else {
        return Ok(());
    };
    let key = pause.key();
    let seen = applied.iter().any(|effect| effect.event == key.event);
    if seen && pause.limit.resets_at.is_none() {
        return Ok(());
    }
    let ends_at = pause.limit.resets_at.unwrap_or_else(|| config.default_cooldown_end(now_epoch_secs));
    if let Some(harness) = &pause.harness {
        let cooldown = Cooldown { harness: harness.clone(), model: None, until: ends_at };
        let cooled = deps.runtime_state.set_cooldown_unless_ended(&cooldown, pause.rested_at);
        if !deps.check(None, "record harness cooldown", cooled)? {
            return Ok(());
        }
        overlay.cool_down(harness, ends_at);
    }
    let recorded = deps.runtime_state.set_aeon_limit(&pause.terminal, pause.harness.as_deref(), ends_at);
    deps.check(None, "record aeon usage limit", recorded)?;
    if seen {
        return Ok(());
    }
    deps.log.record(&DaemonEvent::AeonPausedAtUsageLimit { pause: &pause, cooldown_ends_at: ends_at })?;
    deps.check(None, "record aeon pause", deps.ledger.record_effect(&key, now_epoch_secs))
}

/// Tells the running aeon the questions servitors have put to it and what was said on the threads it started, in one
/// message.
///
/// While polling is paused or stopped, the mail waits. A failed send is logged and retried on the next pass.
///
/// # Errors
///
/// Returns an error if a ledger read or write fails, or if writing `daemon.log` fails.
pub(crate) fn deliver_aeon_mail(
    config: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    observed: &ObservedPass,
    overlay: &mut PassOverlay,
) -> Result<()> {
    let ObservedPass { snapshot, ledger, .. } = observed;
    let Some(aeon) = snapshot.terminals.iter().find(|terminal| is_aeon_terminal(terminal)) else {
        return Ok(());
    };
    let address = aeon.address.as_str();
    let mut mail: Vec<(EffectKey, Letter)> = Vec::new();
    for letter in unheard_questions(config, deps, observed, address)? {
        // A question is new to each aeon, so one that starts later hears those its predecessor left open.
        mail.push((letter_key(address, &letter.id), letter));
    }
    for letter in ledger.letters.get(AEON_TERMINAL_NAME).into_iter().flatten() {
        mail.push((letter_key(AEON_TERMINAL_NAME, &letter.id), letter.clone()));
    }
    if mail.is_empty() {
        return Ok(());
    }
    // Read the state just before the send, so a Pause or Stop that lands during a pass still holds the mail.
    let polling = deps.check(None, "read daemon polling state", deps.ledger.daemon_polling_state())?;
    if polling.stands_by() {
        return Ok(());
    }
    let letters: Vec<Letter> = mail.iter().map(|(_, letter)| letter.clone()).collect();
    if deps.tolerate(None, "send board news to aeon", deps.launcher.send(address, &join_letters(&letters)))?.is_none() {
        return Ok(());
    }
    overlay.message_terminal(address);
    for (key, letter) in &mail {
        deps.check(None, "record board news", deps.ledger.record_effect(key, snapshot.now_epoch_secs))?;
        deps.log.record(&DaemonEvent::LetterDelivered { repo: None, terminal: address, letter })?;
    }
    Ok(())
}

/// Returns the open questions, and the reminders of them, that the aeon at `address` has not heard. Only a question
/// whose servitor still runs earns reminders.
fn unheard_questions(
    config: &DaemonConfig,
    deps: &DaemonDeps<'_>,
    observed: &ObservedPass,
    address: &str,
) -> Result<Vec<Letter>> {
    let ObservedPass { snapshot, ledger, .. } = observed;
    let mut unheard = Vec::new();
    for request in &ledger.open_requests {
        let asker = snapshot.terminals.iter().find(|terminal| board_name(terminal) == Some(request.agent.as_str()));
        let remind = asker.and_then(|asker| asker.labels.get(HARNESS_LABEL)).map(|name| config.stall_minutes(name));
        let Some(letter) = question_letter(request, remind, snapshot.now_epoch_secs) else { continue };
        let heard = deps.ledger.is_effect_applied(&letter_key(address, &letter.id));
        if !deps.check(None, "read board news", heard)? {
            unheard.push(letter);
        }
    }
    Ok(unheard)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use egregore_factory_rules::aeon::AEON_HARNESS_LABEL;
    use egregore_factory_rules::daemon::DaemonConfig;
    use egregore_factory_rules::daemon::world::PassOverlay;
    use egregore_factory_rules::ports::{TerminalActivity, TerminalInfo, UsageLimit};

    use super::{cool_down_limited_aeon, factory_aeon_section};
    use crate::daemon::fakes::{Fakes, locked};

    fn limited_aeon(resets: [Option<u64>; 2]) -> (Vec<u64>, Option<(String, u64)>, usize) {
        let aeon = |resets_at| TerminalInfo {
            address: "t-aeon".to_owned(),
            name: None,
            cwd: PathBuf::from("/tmp"),
            status_state: "done".to_owned(),
            labels: BTreeMap::from([(AEON_HARNESS_LABEL.to_owned(), "claude".to_owned())]),
            activity: TerminalActivity {
                status_since_epoch_secs: Some(50),
                usage_limit: Some(UsageLimit { notice: "Usage limit reached".to_owned(), resets_at }),
                ..TerminalActivity::default()
            },
        };
        let config = DaemonConfig::parse("").expect("config");
        let fakes = Fakes::default();
        for (now, resets_at) in [100, 160].into_iter().zip(resets) {
            let mut overlay = PassOverlay::default();
            cool_down_limited_aeon(&config, &fakes.deps(), Some(&aeon(resets_at)), now, &mut overlay).expect("pass");
        }
        let ends = locked(&fakes.swarm.cooldowns).iter().map(|cooldown| cooldown.until).collect();
        let logged = fakes.log.lines.borrow().len();
        (ends, locked(&fakes.swarm.aeon_limit).take(), logged)
    }

    #[test]
    fn a_limited_aeon_cools_its_harness_in_every_pass_with_a_reset_time_and_once_without() {
        // Setup
        let default_end = 100 + 30 * 60;

        // Execute
        let (with_reset, without_reset) = (limited_aeon([Some(5_000); 2]), limited_aeon([None; 2]));

        // Assert
        let limit = |until| Some(("t-aeon".to_owned(), until));
        assert_eq!(with_reset, (vec![5_000, 5_000], limit(5_000), 1));
        assert_eq!(without_reset, (vec![default_end], limit(default_end), 1));
    }

    #[test]
    fn an_aeon_that_still_shows_a_limit_after_its_recorded_reset_cools_nothing_down_again() {
        // Setup
        let resets = [Some(150), None];

        // Execute
        let seen = limited_aeon(resets);

        // Assert
        assert_eq!(seen, (vec![150], Some(("t-aeon".to_owned(), 150)), 1));
    }

    fn rendered_section() -> String {
        let cfg = DaemonConfig::parse(
            r#"
[projects."acme/app"]
path = "/tmp/app"

[aeon]
watch_minutes = 15
"#,
        )
        .expect("cfg");
        let aeon = cfg.aeon.as_ref().expect("aeon");
        factory_aeon_section(&cfg, aeon).body
    }

    #[test]
    fn factory_aeon_section_carries_factory_duties_decisions_and_guardrails() {
        // Setup & Execute
        let section = rendered_section();

        // Assert
        let d2 = section.find("### 2. Review servitor reports and departures").expect("duty 2");
        let d3 = section.find("### 3. Gate the work").expect("duty 3");
        let d4 = section.find("### 4. Watch the factory").expect("duty 4");
        let d5 = section.find("### 5. Shape issues").expect("duty 5");
        assert!(d2 < d3 && d3 < d4 && d4 < d5);
        for expected in [
            "- `acme/app` at `/tmp/app`",
            "egregore state --new",
            "egregore divine reply <question> <text>",
            "egregore divine post --for <question>",
            "egregore spec review <issue> --approve",
            "egregore spec review <issue> --deny \"<reason>\"",
            "egregore divine post --spec <issue> \"<why>\"",
            "every 15 minutes",
            "egregore config show manifest.review",
            "Follow `issue-authoring`",
            "**No approving pull requests.**",
            "**No merging or pushing to factory branches.**",
            "**No editing servitor worktrees.**",
        ] {
            assert!(section.contains(expected), "missing {expected:?} in:\n{section}");
        }
        assert!(!section.contains("{{"), "{section}");
    }

    #[test]
    fn the_spec_review_duty_checks_the_specs_own_project_design_and_the_whole_purpose() {
        // Setup & Execute
        let section = rendered_section();

        // Assert
        for expected in [
            "In the checkout of the project the spec belongs to, read its design documents",
            "read the documents and code at the remote default branch",
            "never judge another project's spec by them",
            "including work that the acceptance criteria miss",
        ] {
            assert!(section.contains(expected), "missing {expected:?} in:\n{section}");
        }
    }

    #[test]
    fn the_spec_review_duty_describes_each_value_of_the_approval_setting() {
        // Setup & Execute
        let section = rendered_section();

        // Assert
        for expected in [
            "egregore config show manifest.spec",
            "- `aeon` (the default):",
            "- `operator`: the daemon puts each spec on the board",
            "- `both`: you review each spec first.",
        ] {
            assert!(section.contains(expected), "missing {expected:?} in:\n{section}");
        }
    }

    #[test]
    fn the_spec_review_duty_accepts_justified_additions_and_sends_only_the_operators_choices_to_them() {
        // Setup & Execute
        let section = rendered_section();

        // Assert
        for expected in [
            "Never turn a spec down for such an addition alone",
            "Turn down an addition that serves neither",
            "only when the choice is the operator's to make",
            "An addition is not such a choice by itself",
        ] {
            assert!(section.contains(expected), "missing {expected:?} in:\n{section}");
        }
        assert!(!section.contains("widens scope"), "{section}");
    }
}
