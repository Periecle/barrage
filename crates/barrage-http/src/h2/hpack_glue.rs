//! HPACK encoding/decoding glue for barrage.

use crate::h1::conn::ConnError;
use barrage_core::{BarrageError, ErrorCategory};
use hpack::{Decoder, Encoder};

pub struct HpackGlue {
    decoder: Decoder<'static>,
    encoder: Encoder<'static>,
}

impl std::fmt::Debug for HpackGlue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HpackGlue").finish_non_exhaustive()
    }
}

impl HpackGlue {
    pub fn new(_header_table_size: u32) -> Self {
        let encoder = Encoder::new();
        // Currently hpack crate doesn't seem to expose a direct way to set max dynamic table size easily,
        // relying on default behavior for now, which is to follow RFC 7541.
        let decoder = Decoder::new();

        Self { decoder, encoder }
    }

    pub fn encode(&mut self, headers: &[(String, String)]) -> Vec<u8> {
        // Need to convert &[ (String, String) ] to a format hpack::Encoder expects
        // hpack::Encoder::encode takes `impl IntoIterator<Item = (&[u8], &[u8])>`
        let hpack_headers: Vec<(&[u8], &[u8])> = headers
            .iter()
            .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
            .collect();

        self.encoder.encode(hpack_headers)
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<(String, String)>, ConnError> {
        let decoded = self.decoder.decode(data).map_err(|e| ConnError {
            category: ErrorCategory::Protocol,
            source: BarrageError::Runtime(format!("HPACK decode error: {e:?}")),
        })?;

        let mut headers = Vec::with_capacity(decoded.len());
        for (name, value) in decoded {
            let name_str = String::from_utf8(name).map_err(|_| ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("invalid utf8 in header name".into()),
            })?;
            let value_str = String::from_utf8(value).map_err(|_| ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("invalid utf8 in header value".into()),
            })?;
            headers.push((name_str, value_str));
        }

        Ok(headers)
    }
}
