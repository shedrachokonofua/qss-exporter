//! NDJSON line encoding.

use crate::outputs::observations::WriteError;
use serde::Serialize;

/// Encode one JSON value as exactly one newline-terminated NDJSON line.
///
/// The caller owns and reuses `buf`; this function clears it before encoding
/// and enforces the 256 KiB on-disk line limit, including the newline.
pub(crate) fn encode_line<T: Serialize>(value: &T, buf: &mut Vec<u8>) -> Result<(), WriteError> {
    buf.clear();
    serde_json::to_writer(&mut *buf, value)
        .map_err(|error| WriteError::Failed(format!("failed to encode NDJSON record: {error}")))?;
    assert!(
        !buf.contains(&b'\n'),
        "JSON encoder produced a physical newline in an NDJSON line"
    );
    if buf.len() >= 262_144 {
        return Err(WriteError::Failed(format!(
            "record size {} exceeds 262144 bytes including newline",
            buf.len() + 1
        )));
    }
    buf.push(b'\n');
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::encode_line;

    #[test]
    fn encodes_single_line_and_reuses_buffer() {
        let mut buf = vec![1, 2, 3];
        encode_line(&serde_json::json!({"message": "a\nb"}), &mut buf).unwrap();
        assert_eq!(buf, b"{\"message\":\"a\\nb\"}\n");
    }

    #[test]
    fn rejects_lines_over_256_kib() {
        let mut buf = Vec::new();
        let value = "x".repeat(262_143);
        assert!(encode_line(&value, &mut buf).is_err());
    }
}
