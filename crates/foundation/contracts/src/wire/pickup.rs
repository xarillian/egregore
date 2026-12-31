//! Conversions between [`PickupChoices`] and the generated `factory_capnp` builder and reader.

use crate::error::Result;
use crate::factory_capnp as fc;
use crate::pickup::PickupChoices;
use crate::wire::{list_len, read_texts, write_texts};

/// Writes `choices` into `builder`.
pub fn write_choices(mut builder: fc::pickup_choices::Builder<'_>, choices: &PickupChoices) {
    builder.set_open(choices.open);
    write_texts(builder.reborrow().init_labels(list_len(choices.labels.len())), &choices.labels);
    write_texts(builder.reborrow().init_creators(list_len(choices.creators.len())), &choices.creators);
    write_texts(builder.init_statuses(list_len(choices.statuses.len())), &choices.statuses);
}

/// Reads [`PickupChoices`] from `reader`.
///
/// # Errors
///
/// Returns [`Error::Ipc`](crate::error::Error::Ipc) if a field is unreadable.
pub fn read_choices(reader: fc::pickup_choices::Reader<'_>) -> Result<PickupChoices> {
    Ok(PickupChoices {
        open: reader.get_open(),
        labels: read_texts(reader.get_labels()?)?,
        creators: read_texts(reader.get_creators()?)?,
        statuses: read_texts(reader.get_statuses()?)?,
    })
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn pickup_choices_survive_the_wire(
            (open, labels, creators, statuses) in any::<(u32, Vec<String>, Vec<String>, Vec<String>)>()
        ) {
            // Setup
            let sent = PickupChoices { open, labels, creators, statuses };
            let mut message = capnp::message::Builder::new_default();

            // Execute
            write_choices(message.init_root(), &sent);
            let received = read_choices(message.get_root_as_reader().expect("root")).expect("choices");

            // Assert
            prop_assert_eq!(received, sent);
        }
    }
}
