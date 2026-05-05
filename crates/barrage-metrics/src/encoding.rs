//! HDR histogram dump encoding: V2 binary → zstd → base64.
//!
//! Round-trippable for offline analysis with HdrHistogram tooling that
//! understands the V2 format.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hdrhistogram::serialization::{Deserializer, Serializer, V2Serializer};
use hdrhistogram::Histogram;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EncodingError {
    #[error("hdr serialize: {0}")]
    Serialize(String),
    #[error("hdr deserialize: {0}")]
    Deserialize(String),
    #[error("zstd: {0}")]
    Zstd(#[from] std::io::Error),
    #[error("base64: {0}")]
    Base64(String),
}

pub const ENCODING_TAG: &str = "hdr-v2-zstd-b64";

pub fn encode(h: &Histogram<u64>) -> Result<String, EncodingError> {
    let mut binary = Vec::new();
    let mut ser = V2Serializer::new();
    ser.serialize(h, &mut binary)
        .map_err(|e| EncodingError::Serialize(format!("{e:?}")))?;
    let compressed = zstd::stream::encode_all(binary.as_slice(), 3)?;
    Ok(B64.encode(&compressed))
}

pub fn decode(s: &str) -> Result<Histogram<u64>, EncodingError> {
    let compressed = B64
        .decode(s.as_bytes())
        .map_err(|e| EncodingError::Base64(e.to_string()))?;
    let binary = zstd::stream::decode_all(compressed.as_slice())?;
    let mut de = Deserializer::new();
    de.deserialize(&mut binary.as_slice())
        .map_err(|e| EncodingError::Deserialize(format!("{e:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::histogram::new_histogram;

    #[test]
    fn round_trip_preserves_values() {
        let mut h = new_histogram();
        for v in [10_u64, 100, 1_000, 10_000, 100_000] {
            h.record(v).unwrap();
        }
        let s = encode(&h).unwrap();
        let h2 = decode(&s).unwrap();
        assert_eq!(h.len(), h2.len());
        for q in [0.5_f64, 0.99, 0.999] {
            assert_eq!(h.value_at_quantile(q), h2.value_at_quantile(q));
        }
    }
}
