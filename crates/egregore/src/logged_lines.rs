//! A structured log that a test reads back.

use std::cell::RefCell;
use std::path::Path;

use egregore_contracts::{LogRecord, StructuredLog};

/// Keeps the verb and the text of each record.
#[derive(Default)]
pub(crate) struct Lines(pub(crate) RefCell<Vec<String>>);

impl StructuredLog for Lines {
    fn emit(&self, record: &LogRecord) -> egregore_contracts::Result<()> {
        self.0.borrow_mut().push(format!("{} {}", record.verb, record.text));
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }

    fn path(&self) -> Option<&Path> {
        None
    }
}
