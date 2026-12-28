//! Whether an agent's commits and pull requests may carry model attribution, and how that setting reaches the
//! processes that check for it: an environment variable in the agent's terminal, and a hidden marker in a pull
//! request body for review triage, which reads no machine config.

use std::env;
use std::ffi::OsStr;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::body_marker::end_with_marker;

/// The environment variable that tells the checks run in a launched agent's terminal what its setting is.
pub const MODEL_ATTRIBUTION_ENV: &str = "EGREGORE_MODEL_ATTRIBUTION";

/// The line a pull request body carries when it was opened with model attribution allowed.
const MARKER: &str = "<!-- egregore:model-attribution allowed -->";

/// What `model_attribution` in an `[agents.<role>]` table says, written there as a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(from = "bool")]
pub enum ModelAttribution {
    #[default]
    Refused,
    Allowed,
}

impl From<bool> for ModelAttribution {
    fn from(allowed: bool) -> Self {
        if allowed { Self::Allowed } else { Self::Refused }
    }
}

impl ModelAttribution {
    /// Returns the setting of the terminal this process runs in. Returns [`Self::Refused`] in a terminal that egregore
    /// did not launch.
    #[must_use]
    pub fn from_env() -> Self {
        let allowed = env::var_os(MODEL_ATTRIBUTION_ENV).as_deref() == Some(OsStr::new(Self::Allowed.env_value()));
        Self::from(allowed)
    }

    /// Returns the value of [`MODEL_ATTRIBUTION_ENV`] that states this setting.
    #[must_use]
    pub const fn env_value(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Allowed => "allowed",
        }
    }

    /// Returns [`Self::Allowed`] when a line of `body` is the marker. A line that a fenced code block quotes is not.
    #[must_use]
    pub fn in_body(body: &str) -> Self {
        Self::from(!marker_line_numbers(body).is_empty())
    }

    /// Returns `body` marked with this setting. [`Self::Allowed`] ends it with exactly one marker line, and
    /// [`Self::Refused`] removes every marker line, leaving a body without one as it is. Quoted lines stay.
    #[must_use]
    pub fn mark_body(self, body: &str) -> String {
        if self == Self::Refused && Self::in_body(body) == Self::Refused {
            return body.to_owned();
        }
        let markers = marker_line_numbers(body);
        let kept = body.split('\n').enumerate().filter(|(number, _)| !markers.contains(number)).map(|(_, line)| line);
        end_with_marker(kept, (self == Self::Allowed).then_some(MARKER))
    }
}

/// Returns which lines of `body`, counted from zero, are the marker. A fence that never closes quotes nothing, so that
/// a marker added at the end of any body is read.
fn marker_line_numbers(body: &str) -> Vec<usize> {
    let mut markers = Vec::new();
    // The marker lines since the open fence, which count unless that fence closes.
    let mut fenced: Option<Vec<usize>> = None;
    for (number, line) in body.split('\n').enumerate() {
        if line.trim_start().starts_with("```") {
            // Open a fence, or close one and drop the marker lines it quoted.
            fenced = fenced.xor(Some(Vec::new()));
        } else if line.trim() == MARKER {
            fenced.as_mut().unwrap_or(&mut markers).push(number);
        }
    }
    markers.extend(fenced.into_iter().flatten());
    markers
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{self, Write as _};
    use std::process::Command;

    use proptest::prelude::*;

    use super::{MARKER, MODEL_ATTRIBUTION_ENV, ModelAttribution};

    /// Prints the setting of this process's terminal, for the test that runs this one with the variable set.
    #[test]
    fn prints_the_setting_of_this_terminal() {
        writeln!(io::stdout(), "setting={:?}", ModelAttribution::from_env()).expect("stdout");
    }

    /// Returns what a child of this test process prints as the setting of a terminal whose variable holds `value`.
    fn setting_printed_with(value: Option<&str>) -> io::Result<String> {
        let mut child = Command::new(env::current_exe()?);
        child.args(["model_attribution::tests::prints_the_setting_of_this_terminal", "--exact", "--nocapture"]);
        match value {
            Some(value) => child.env(MODEL_ATTRIBUTION_ENV, value),
            None => child.env_remove(MODEL_ATTRIBUTION_ENV),
        };
        Ok(String::from_utf8_lossy(&child.output()?.stdout).into_owned())
    }

    #[test]
    fn a_terminal_has_the_setting_its_environment_states_and_refuses_attribution_without_one() {
        // Setup
        let values = [Some("allowed"), Some("refused"), None];

        // Execute
        let [allowed, refused, unset] = values.map(|value| setting_printed_with(value).expect("child"));

        // Assert
        assert!(allowed.contains("setting=Allowed"), "{allowed}");
        assert!(refused.contains("setting=Refused"), "{refused}");
        assert!(unset.contains("setting=Refused"), "{unset}");
    }

    /// Bodies that hold marker lines among their text often enough to matter.
    fn bodies() -> impl Strategy<Value = String> {
        let line = prop_oneof![
            any::<String>(),
            Just(MARKER.to_owned()),
            Just(format!("  {MARKER}\r")),
            Just("```".to_owned()),
        ];
        prop::collection::vec(line, 0..6).prop_map(|lines| lines.join("\n"))
    }

    proptest! {
        #[test]
        fn a_body_reads_as_the_setting_it_was_marked_with_and_marking_again_changes_nothing(body in bodies()) {
            for setting in [ModelAttribution::Allowed, ModelAttribution::Refused] {
                // Execute
                let marked = setting.mark_body(&body);

                // Assert
                prop_assert_eq!(ModelAttribution::in_body(&marked), setting);
                prop_assert_eq!(setting.mark_body(&marked), marked);
            }
        }
    }

    #[test]
    fn a_body_without_a_marker_is_left_as_it_is_when_attribution_is_refused() {
        // Setup
        let body = "Closes #12\n\nText with a trailing newline.\n";

        // Execute
        let marked = ModelAttribution::Refused.mark_body(body);

        // Assert
        assert_eq!(marked, body);
    }

    #[test]
    fn a_marker_quoted_inside_a_line_allows_nothing() {
        // Setup
        let body = format!("The body carries `{MARKER}` when the setting is on.");

        // Execute
        let setting = ModelAttribution::in_body(&body);

        // Assert
        assert_eq!(setting, ModelAttribution::Refused);
    }

    #[test]
    fn a_marker_quoted_in_a_code_block_allows_nothing_and_stays_in_the_body() {
        // Setup
        let body = format!("The body carries:\n\n```\n{MARKER}\n```");

        // Execute
        let setting = ModelAttribution::in_body(&body);
        let refused = ModelAttribution::Refused.mark_body(&body);

        // Assert
        assert_eq!((setting, refused), (ModelAttribution::Refused, body));
    }
}
