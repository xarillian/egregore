//! Reads a TOML table of tables, such as `[harnesses.claude]`, into a list that keeps the file's order.

use std::fmt;
use std::marker::PhantomData;

use serde::Deserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};

/// An entry written as a table under its own key, such as `[harnesses.claude]`.
pub(crate) trait Keyed: Sized {
    /// The fields under the key.
    type Fields: DeserializeOwned;

    /// Builds the entry from its key and the fields under it.
    fn from_keyed(key: String, fields: Self::Fields) -> Self;
}

/// Deserializes a table of tables into its entries, in the order the file lists them.
pub(crate) fn keyed<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Keyed,
{
    deserializer.deserialize_map(KeyedVisitor(PhantomData))
}

struct KeyedVisitor<T>(PhantomData<T>);

impl<'de, T: Keyed> Visitor<'de> for KeyedVisitor<T> {
    type Value = Vec<T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a table of tables, one per key")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some((key, fields)) = map.next_entry::<String, T::Fields>()? {
            entries.push(T::from_keyed(key, fields));
        }
        Ok(entries)
    }
}
