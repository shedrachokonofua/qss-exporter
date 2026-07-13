//! Observation identity derivation helpers.

use sha2::{Digest, Sha256};

/// Derives a deterministic, replay-safe 32-character hex `observation_id`.
///
/// The schema version and each component are separated by NUL bytes before
/// hashing. The first 128 bits are retained as the public v1 identifier.
pub fn derive_observation_id(
    source_instance: &str,
    source_type: &str,
    kind: &str,
    snapshot_id: &str,
    identity_key: &str,
    content_key: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"1\0");
    hasher.update(source_instance.as_bytes());
    hasher.update(b"\0");
    hasher.update(source_type.as_bytes());
    hasher.update(b"\0");
    hasher.update(kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(snapshot_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(identity_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(content_key.as_bytes());
    let hex_string = hex::encode(hasher.finalize());
    hex_string[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::derive_observation_id;

    #[test]
    fn identity_derivation_is_deterministic_and_component_sensitive() {
        let id = derive_observation_id("gw1", "qss_switch", "device", "01H", "serial", "v1");
        assert_eq!(id.len(), 32);
        assert_eq!(
            id,
            derive_observation_id("gw1", "qss_switch", "device", "01H", "serial", "v1")
        );
        assert_ne!(
            id,
            derive_observation_id("gw2", "qss_switch", "device", "01H", "serial", "v1")
        );
    }
}
