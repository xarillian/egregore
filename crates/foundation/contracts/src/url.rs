//! Encodes values for URLs.

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// Percent-encodes a single URL path segment, leaving unreserved URI characters untouched.
#[must_use]
pub fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX_UPPER[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX_UPPER[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::encode_path_segment;

    #[test]
    fn encodes_reserved_characters_and_preserves_unreserved() {
        // Setup
        let segment = "feat/issue-42_a.b~c?x=1&y=2 100%";

        // Execute
        let encoded = encode_path_segment(segment);

        // Assert
        assert_eq!(encoded, "feat%2Fissue-42_a.b~c%3Fx%3D1%26y%3D2%20100%25");
    }

    #[test]
    fn encodes_multibyte_utf8_bytes_in_uppercase_hex() {
        // Setup
        let segment = "café";

        // Execute
        let encoded = encode_path_segment(segment);

        // Assert
        assert_eq!(encoded, "caf%C3%A9");
    }

    proptest! {
        #[test]
        fn encoded_output_contains_only_unreserved_or_uppercase_percent_triplets(value in ".*") {
            let encoded = encode_path_segment(&value);
            let bytes = encoded.as_bytes();
            let mut decoded = Vec::new();
            let mut i = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'%' {
                    prop_assert!(i + 2 < bytes.len());
                    let hi = hex_nibble(bytes[i + 1]);
                    let lo = hex_nibble(bytes[i + 2]);
                    prop_assert!(hi.is_some() && lo.is_some());
                    decoded.push((hi.expect("checked") << 4) | lo.expect("checked"));
                    i += 3;
                } else {
                    prop_assert!(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'));
                    decoded.push(b);
                    i += 1;
                }
            }
            prop_assert_eq!(decoded, value.as_bytes());
        }
    }

    fn hex_nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
}
