//! API keys: generation and hashing. Keys are never stored, only their SHA-256.

/// Prefix of every generated key, so secret scanners can recognise leaked keys.
pub const PREFIX: &str = "smcp_";

/// A new random key and the lowercase hex SHA-256 to put in the config.
pub fn generate() -> (String, String) {
    use base64::Engine;
    let bytes: [u8; 32] = rand::random();
    let key = format!(
        "{PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    let digest = hex(&hash(&key));
    (key, digest)
}

/// Bytes as lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a presented key.
pub fn hash(key: &str) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(key.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_key_has_prefix_and_43_chars_after_it() {
        let (key, _) = generate();
        let rest = key.strip_prefix(PREFIX).expect("prefix");
        assert_eq!(rest.len(), 43, "32 bytes base64url without padding");
        assert!(
            rest.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(generate().0, key, "keys are random");
    }
}
