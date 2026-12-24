//! Fail-closed secret redaction before writing session events or facts into SQLite.

use std::ops::Range;

pub use egregore_betterleaks::Finding;
use egregore_betterleaks::ScanError;

use crate::error::{Error, Result};

/// Strategy interface for secret redaction (defaulting to [`BetterleaksMasker`]).
pub trait Masker {
    /// Masks secrets across `texts`, returning redacted copies in identical order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Mask`] when scanning cannot complete fail-closed.
    fn mask_secrets(&self, texts: &[String]) -> Result<Vec<String>>;
}

/// Fail-closed secret scanner backed by the `betterleaks` CLI.
#[derive(Debug, Clone, Default)]
pub struct BetterleaksMasker {
    binary: Option<String>,
}

impl BetterleaksMasker {
    /// Constructs a masker invoking `betterleaks` on `PATH`.
    #[must_use]
    pub const fn new() -> Self {
        Self { binary: None }
    }

    /// Constructs a masker invoking an explicit `binary` path (for tests).
    #[must_use]
    pub fn with_binary(binary: impl Into<String>) -> Self {
        Self { binary: Some(binary.into()) }
    }

    fn scan(&self, joined: &str) -> Result<Vec<Finding>> {
        egregore_betterleaks::scan(self.binary.as_deref(), joined).map_err(|err| match err {
            ScanError::NotInstalled => Error::Mask(
                "betterleaks is not installed, and nothing is logged or stored unmasked; install betterleaks first"
                    .to_owned(),
            ),
            ScanError::Failed(reason) => Error::Mask(reason),
        })
    }
}

impl Masker for BetterleaksMasker {
    fn mask_secrets(&self, texts: &[String]) -> Result<Vec<String>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let joined = texts.join("\n");
        let findings = self.scan(&joined)?;
        if findings.is_empty() {
            return Ok(texts.to_vec());
        }
        Ok(apply_findings(texts, &findings))
    }
}

/// Applies parsed `betterleaks` [`Finding`] entries to `texts`.
///
/// Masks only the secret where a text holds the match word for word, so surrounding prose remains intact. Masks every
/// line the finding covers otherwise, as for a decoded match or one that runs across several texts.
#[must_use]
pub fn apply_findings(texts: &[String], findings: &[Finding]) -> Vec<String> {
    let mut lines_before = 0;
    let last_line = texts.iter().map(|text| text.split('\n').count()).sum();
    texts
        .iter()
        .map(|text| {
            let masks = findings.iter().flat_map(|finding| masks_in(text, lines_before, last_line, finding)).collect();
            lines_before += text.split('\n').count();
            apply_masks(text, masks)
        })
        .collect()
}

/// A byte range of one text to replace, and the rule that found the secret in it.
struct Mask<'a> {
    range: Range<usize>,
    rule_id: &'a str,
}

/// Returns the masks `finding` needs in `text`, which starts after `lines_before` of the `last_line` lines scanned.
fn masks_in<'a>(text: &str, lines_before: usize, last_line: usize, finding: &'a Finding) -> Vec<Mask<'a>> {
    // Clamp a line number outside the scanned text, so its secret is still looked for.
    let first = finding.start_line.max(1).min(last_line);
    let last = finding.end_line.max(first).min(last_line);
    let covered: Vec<Range<usize>> = (lines_before + 1..)
        .zip(line_ranges(text))
        .filter(|(number, _)| (first..=last).contains(number))
        .map(|(_, range)| range)
        .collect();
    if covered.is_empty() {
        return Vec::new();
    }
    let verbatim = secret_ranges(text, finding);
    let ranges = if verbatim.is_empty() { covered } else { verbatim };
    ranges.into_iter().map(|range| Mask { range, rule_id: &finding.rule_id }).collect()
}

fn line_ranges(text: &str) -> impl Iterator<Item = Range<usize>> {
    text.split('\n').scan(0, |next, line| {
        let start = *next;
        *next = start + line.len() + 1;
        Some(start..start + line.len())
    })
}

/// Returns where the secret sits in each word-for-word copy of the match in `text`.
fn secret_ranges(text: &str, finding: &Finding) -> Vec<Range<usize>> {
    if finding.secret.is_empty() {
        return Vec::new();
    }
    occurrences(text, &finding.match_text)
        .flat_map(|matched| {
            occurrences(&finding.match_text, &finding.secret)
                .map(move |secret| matched.start + secret.start..matched.start + secret.end)
        })
        .collect()
}

/// Returns every place `part` occurs in `text`, overlapping ones included. A finding names only its lines, so any of
/// them may be the secret.
fn occurrences(text: &str, part: &str) -> impl Iterator<Item = Range<usize>> {
    text.char_indices()
        .map(|(start, _)| start..start + part.len())
        .filter(move |range| text.get(range.clone()) == Some(part))
}

/// Replaces each masked range of `text`. Overlapping ranges become one, named after the rule of the earliest.
fn apply_masks(text: &str, mut masks: Vec<Mask<'_>>) -> String {
    masks.sort_by_key(|mask| (mask.range.start, mask.range.end));
    let mut merged: Vec<Mask<'_>> = Vec::with_capacity(masks.len());
    for mask in masks {
        match merged.last_mut() {
            Some(last) if mask.range.start < last.range.end || mask.range == last.range => {
                last.range.end = last.range.end.max(mask.range.end);
            }
            _ => merged.push(mask),
        }
    }
    let mut masked = text.to_owned();
    for Mask { range, rule_id } in merged.into_iter().rev() {
        masked.replace_range(range, &format!("[masked: {rule_id}]"));
    }
    masked
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_test_support::write_executable;

    use super::{BetterleaksMasker, Finding, Masker as _, apply_findings};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_bin(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("eg-mask-{label}-{}-{n}", std::process::id()))
    }

    #[test]
    fn apply_findings_redacts_verbatim_secret_inline_while_keeping_surrounding_text() {
        // Setup
        let texts = vec![
            "first line\nsecond line".to_owned(),
            "token = ghp_secret123456 end".to_owned(),
            "untouched third entry".to_owned(),
        ];
        let findings = vec![Finding {
            start_line: 3,
            end_line: 3,
            match_text: "token = ghp_secret123456".to_owned(),
            secret: "ghp_secret123456".to_owned(),
            rule_id: "github-pat".to_owned(),
        }];

        // Execute
        let masked = apply_findings(&texts, &findings);

        // Assert
        assert_eq!(masked[0], "first line\nsecond line");
        assert_eq!(masked[1], "token = [masked: github-pat] end");
        assert_eq!(masked[2], "untouched third entry");
    }

    #[test]
    fn apply_findings_replaces_entire_line_range_for_non_verbatim_findings() {
        // Setup
        let texts = vec!["keep\nencoded line 1\nencoded line 2\nafter".to_owned()];
        let findings = vec![Finding {
            start_line: 2,
            end_line: 3,
            match_text: "decoded-secret".to_owned(),
            secret: "decoded-secret".to_owned(),
            rule_id: "generic-api-key".to_owned(),
        }];

        // Execute
        let masked = apply_findings(&texts, &findings);

        // Assert
        assert_eq!(masked[0], "keep\n[masked: generic-api-key]\n[masked: generic-api-key]\nafter");
    }

    #[test]
    fn secrets_that_touch_keep_their_own_masks_and_a_line_found_twice_gets_one() {
        // Setup
        let found = |line, text: &str, rule: &str| Finding {
            start_line: line,
            end_line: line,
            match_text: text.to_owned(),
            secret: text.to_owned(),
            rule_id: rule.to_owned(),
        };
        let texts = ["FIRSTSECOND\nencoded\n".to_owned()];
        let findings = [
            found(1, "FIRST", "one"),
            found(1, "SECOND", "two"),
            found(2, "decoded", "three"),
            found(2, "decoded", "four"),
            found(3, "decoded", "five"),
            found(3, "decoded", "six"),
        ];

        // Execute
        let masked = apply_findings(&texts, &findings);

        // Assert
        assert_eq!(masked, ["[masked: one][masked: two]\n[masked: three]\n[masked: five]"]);
    }

    #[test]
    fn a_secret_is_masked_even_when_its_finding_names_a_line_that_does_not_exist() {
        // Setup
        let texts = ["key=SECRET".to_owned()];
        let on_line = |line| Finding {
            start_line: line,
            end_line: line,
            match_text: "key=SECRET".to_owned(),
            secret: "SECRET".to_owned(),
            rule_id: "rule".to_owned(),
        };

        // Execute
        let before_the_first = apply_findings(&texts, &[on_line(0)]);
        let after_the_last = apply_findings(&texts, &[on_line(9)]);

        // Assert
        assert_eq!(before_the_first, ["key=[masked: rule]"]);
        assert_eq!(after_the_last, ["key=[masked: rule]"]);
    }

    #[test]
    fn betterleaks_masker_handles_empty_clean_finding_and_errors() {
        // Setup
        let clean_bin = temp_bin("clean");
        let dirty_bin = temp_bin("dirty");
        let fail_bin = temp_bin("fail");
        write_executable(&clean_bin, "#!/bin/sh\ncat > /dev/null\nprintf '[]'\n").expect("clean bin");
        write_executable(
            &dirty_bin,
            "#!/bin/sh\ncat > /dev/null\nprintf '[{\"StartLine\":1,\"EndLine\":1,\"Match\":\"k=sec\",\"Secret\":\"sec\",\"RuleID\":\"r1\"}]'\n",
        )
        .expect("dirty bin");
        write_executable(&fail_bin, "#!/bin/sh\nexit 2\n").expect("fail bin");

        // Execute
        let empty = BetterleaksMasker::with_binary(clean_bin.to_string_lossy()).mask_secrets(&[]).expect("empty");
        let clean = BetterleaksMasker::with_binary(clean_bin.to_string_lossy())
            .mask_secrets(&["hello".to_owned()])
            .expect("clean");
        let dirty = BetterleaksMasker::with_binary(dirty_bin.to_string_lossy())
            .mask_secrets(&["k=sec".to_owned()])
            .expect("dirty");
        let failed = BetterleaksMasker::with_binary(fail_bin.to_string_lossy()).mask_secrets(&["hello".to_owned()]);
        let missing = BetterleaksMasker::with_binary("nonexistent-betterleaks-999").mask_secrets(&["hello".to_owned()]);

        // Assert
        assert!(empty.is_empty());
        assert_eq!(clean, vec!["hello".to_owned()]);
        assert_eq!(dirty, vec!["k=[masked: r1]".to_owned()]);
        assert!(failed.is_err());
        assert!(missing.expect_err("missing").to_string().contains("not installed"));
        drop(std::fs::remove_file(&clean_bin));
        drop(std::fs::remove_file(&dirty_bin));
        drop(std::fs::remove_file(&fail_bin));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{Finding, apply_findings};

    /// Marks the characters that belong to a secret. Surrounding prose and rule names use none of them.
    fn is_secret(ch: char) -> bool {
        ch.is_ascii_uppercase()
    }

    fn finding(start_line: usize, end_line: usize, match_text: &str, secret: &str, rule_id: &str) -> Finding {
        Finding {
            start_line,
            end_line,
            match_text: match_text.to_owned(),
            secret: secret.to_owned(),
            rule_id: rule_id.to_owned(),
        }
    }

    proptest! {
        #[test]
        fn two_rules_matching_overlapping_parts_of_a_secret_mask_it_once_as_a_whole(
            head in "[A-H]{1,6}",
            shared in "[I-P]{1,6}",
            tail in "[Q-Z]{1,6}",
            prefix in "[a-z= ]{0,6}",
            suffix in "[a-z ]{0,6}",
        ) {
            // Setup
            let texts = [format!("{prefix}{head}{shared}{tail}{suffix}")];
            let (first, second) = (format!("{head}{shared}"), format!("{shared}{tail}"));
            let findings = [
                finding(1, 1, &format!("{prefix}{first}"), &first, "first-rule"),
                finding(1, 1, &format!("{second}{suffix}"), &second, "second-rule"),
            ];

            // Execute
            let masked = apply_findings(&texts, &findings);

            // Assert
            prop_assert_eq!(masked, [format!("{prefix}[masked: first-rule]{suffix}")]);
        }

        #[test]
        fn a_secret_repeated_inside_its_own_match_is_masked_each_time(
            secret in "[A-Z]{4,8}",
            between in "[a-z= ]{1,6}",
            times in 1_usize..4,
        ) {
            // Setup
            let text = vec![secret.as_str(); times].join(&between);

            // Execute
            let masked = apply_findings(std::slice::from_ref(&text), &[finding(1, 1, &text, &secret, "rule")]);

            // Assert
            prop_assert!(!masked[0].contains(is_secret), "{masked:?}");
        }

        #[test]
        fn a_secret_split_across_events_is_masked_in_each_of_them(
            lines in prop::collection::vec("[A-Z]{1,6}", 2..6),
            cut in any::<prop::sample::Index>(),
        ) {
            // Setup
            let (first, second) = lines.split_at(1 + cut.index(lines.len() - 1));
            let texts = ["before".to_owned(), first.join("\n"), second.join("\n"), "after".to_owned()];
            let secret = lines.join("\n");

            // Execute
            let masked = apply_findings(&texts, &[finding(2, 1 + lines.len(), &secret, &secret, "private-key")]);

            // Assert
            prop_assert!(!masked.concat().contains(is_secret), "{masked:?}");
            prop_assert_eq!((masked[0].as_str(), masked[3].as_str()), ("before", "after"));
        }
    }
}
