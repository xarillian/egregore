//! Conversions between the [`crate::usage`] types and the generated `factory_capnp` builders and readers.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::swarm::Cooldown;
use crate::usage::{AllowanceLimit, HarnessUsage, LimitWindow, RoleTokens};
use crate::wire::{list_len, read_optional, read_text, write_list};

/// Writes `usage` into `builder`. Each cooldown is written without its harness, which is `usage.id`.
pub fn write_usage(mut builder: fc::harness_usage::Builder<'_>, usage: &HarnessUsage) {
    builder.set_id(&usage.id);
    write_list(builder.reborrow().init_limits(list_len(usage.limits.len())), &usage.limits, write_limit);
    write_list(builder.reborrow().init_cooldowns(list_len(usage.cooldowns.len())), &usage.cooldowns, write_cooldown);
    write_list(builder.init_tokens(list_len(usage.tokens.len())), &usage.tokens, write_tokens);
}

/// Writes `limit` into `builder`.
pub fn write_limit(mut builder: fc::allowance_limit::Builder<'_>, limit: &AllowanceLimit) {
    builder.set_window(match limit.window {
        LimitWindow::FiveHour => fc::LimitWindow::FiveHour,
        LimitWindow::Week => fc::LimitWindow::Week,
        LimitWindow::Spend => fc::LimitWindow::Spend,
    });
    if let Some(group) = &limit.group {
        builder.set_has_group(true);
        builder.set_group(group);
    }
    builder.set_used_percent(limit.used_percent);
    if let Some(resets_at) = limit.resets_at {
        builder.set_has_resets_at(true);
        builder.set_resets_at(resets_at);
    }
}

fn write_cooldown(mut builder: fc::harness_cooldown::Builder<'_>, cooldown: &Cooldown) {
    if let Some(model) = &cooldown.model {
        builder.set_has_model(true);
        builder.set_model(model);
    }
    builder.set_until(cooldown.until);
}

fn write_tokens(mut builder: fc::role_tokens::Builder<'_>, tokens: &RoleTokens) {
    builder.set_role(&tokens.role);
    if let Some(archon) = &tokens.archon {
        builder.set_has_archon(true);
        builder.set_archon(archon);
    }
    builder.set_output(tokens.output);
}

/// Reads a [`HarnessUsage`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_usage(reader: fc::harness_usage::Reader<'_>) -> Result<HarnessUsage> {
    let id = read_text(reader.get_id())?;
    let cooldowns =
        reader.get_cooldowns()?.iter().map(|cooldown| read_cooldown(cooldown, &id)).collect::<Result<_>>()?;
    Ok(HarnessUsage {
        limits: read_limits(reader.get_limits()?)?,
        cooldowns,
        tokens: reader.get_tokens()?.iter().map(read_tokens).collect::<Result<_>>()?,
        id,
    })
}

/// Reads every [`AllowanceLimit`] of `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::Error::Ipc) if a field is unreadable or holds a value outside the schema.
pub fn read_limits(reader: capnp::struct_list::Reader<'_, fc::allowance_limit::Owned>) -> Result<Vec<AllowanceLimit>> {
    reader.iter().map(read_limit).collect()
}

fn read_limit(reader: fc::allowance_limit::Reader<'_>) -> Result<AllowanceLimit> {
    Ok(AllowanceLimit {
        window: match reader.get_window()? {
            fc::LimitWindow::FiveHour => LimitWindow::FiveHour,
            fc::LimitWindow::Week => LimitWindow::Week,
            fc::LimitWindow::Spend => LimitWindow::Spend,
        },
        group: read_optional(reader.get_has_group().then(|| reader.get_group()))?,
        used_percent: reader.get_used_percent(),
        resets_at: reader.get_has_resets_at().then(|| reader.get_resets_at()),
    })
}

fn read_cooldown(reader: fc::harness_cooldown::Reader<'_>, harness: &str) -> Result<Cooldown> {
    Ok(Cooldown {
        harness: harness.to_owned(),
        model: read_optional(reader.get_has_model().then(|| reader.get_model()))?,
        until: reader.get_until(),
    })
}

fn read_tokens(reader: fc::role_tokens::Reader<'_>) -> Result<RoleTokens> {
    Ok(RoleTokens {
        role: read_text(reader.get_role())?,
        archon: read_optional(reader.get_has_archon().then(|| reader.get_archon()))?,
        output: reader.get_output(),
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn limit() -> impl Strategy<Value = AllowanceLimit> {
        let windows = vec![LimitWindow::FiveHour, LimitWindow::Week, LimitWindow::Spend];
        (prop::sample::select(windows), any::<Option<String>>(), any::<u32>(), any::<Option<u64>>()).prop_map(
            |(window, group, used_percent, resets_at)| AllowanceLimit { window, group, used_percent, resets_at },
        )
    }

    fn tokens() -> impl Strategy<Value = RoleTokens> {
        any::<(String, Option<String>, u64)>().prop_map(|(role, archon, output)| RoleTokens { role, archon, output })
    }

    /// Every cooldown is one of the harness's own, as `UsageViewer` filters them by harness.
    fn usage() -> impl Strategy<Value = HarnessUsage> {
        (
            any::<String>(),
            prop::collection::vec(limit(), 0..4),
            any::<Vec<(Option<String>, u64)>>(),
            prop::collection::vec(tokens(), 0..4),
        )
            .prop_map(|(id, limits, cooldowns, tokens)| {
                let cooldowns = cooldowns
                    .into_iter()
                    .map(|(model, until)| Cooldown { harness: id.clone(), model, until })
                    .collect();
                HarnessUsage { id, limits, cooldowns, tokens }
            })
    }

    proptest! {
        #[test]
        fn a_harness_usage_survives_the_wire(sent in usage()) {
            // Setup
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_usage(message.init_root(), &sent);
            let received = read_usage(message.get_root_as_reader().expect("root")).expect("usage");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
