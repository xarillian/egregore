//! Digest that stays the same across releases, for telling whether a text changed.

/// Returns the 64-bit FNV-1a digest of `parts`. It keeps the boundaries between parts, so `["ab", "c"]` and
/// `["a", "bc"]` differ.
#[must_use]
pub fn fnv1a_digest<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> u64 {
    const PRIME: u64 = 0x0100_0000_01b3;
    // No UTF-8 text holds this byte.
    const PART_END: u8 = 0xff;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &byte in part.iter().chain(&[PART_END]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::fnv1a_digest;

    #[test]
    fn a_digest_stays_the_same_across_releases_and_keeps_the_boundaries_between_parts() {
        // Execute
        let digests =
            [["ab", "c"], ["a", "bc"]].map(|parts| format!("{:016x}", fnv1a_digest(parts.map(str::as_bytes))));

        // Assert
        assert_eq!(digests, ["20ba9b3025a8b421", "a0a3542c19b900ab"]);
    }
}
