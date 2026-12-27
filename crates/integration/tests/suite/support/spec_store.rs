//! The spec store double of `crates/factory/workflows`, and one shared empty store.

use std::sync::OnceLock;

#[path = "../../../../factory/workflows/tests/passes/spec_store.rs"]
mod memory;

pub(crate) use memory::MemorySpecStore;

/// Returns a shared empty [`MemorySpecStore`] for integration tests that do not exercise spec storage.
pub(crate) fn empty_specs() -> &'static MemorySpecStore {
    static STORE: OnceLock<MemorySpecStore> = OnceLock::new();
    STORE.get_or_init(MemorySpecStore::new)
}
