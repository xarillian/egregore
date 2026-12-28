//! The wait for a spec review, which has no end now: a spec goes to an implementing agent only once approved.

use toml_edit::{DocumentMut, Item};

use super::{ConfigFile, Removal, Rewrite};
use crate::error::Result;

const NO_TIMEOUT: &str = "a spec waits until it is approved or denied, so delete it";

pub(super) const MACHINE_MINUTES: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.get("demiurge")?.get("spec_review_minutes").map(|_| "demiurge.spec_review_minutes".to_owned()),
    replacement: NO_TIMEOUT,
    rewrite: Rewrite::InPlace(|document| delete(document, "demiurge", "spec_review_minutes")),
};

pub(super) const MANIFEST_MINUTES: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| table.get("spec")?.get("review_minutes").map(|_| "spec.review_minutes".to_owned()),
    replacement: NO_TIMEOUT,
    rewrite: Rewrite::InPlace(|document| delete(document, "spec", "review_minutes")),
};

fn delete(document: &mut DocumentMut, table: &str, key: &str) -> Result<Vec<String>> {
    let removed = document.get_mut(table).and_then(Item::as_table_like_mut).and_then(|table| table.remove(key));
    Ok(removed
        .map(|_| format!("Deleted [{table}] {key}, because a spec waits until it is approved or denied."))
        .into_iter()
        .collect())
}
