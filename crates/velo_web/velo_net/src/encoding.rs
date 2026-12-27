//! Streaming/buffered HTTP `Content-Encoding` decoders (`gzip`, `deflate`, `br`, `zstd`).

use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use std::io::Read;
use thiserror::Error;

/// Upper bound on decompressed response payload size to guard against zip bombs (64 MiB).
const MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum EncodingError {
    #[error("failed to decode `{encoding}` content: {message}")]
    DecodeFailed { encoding: String, message: String },
    #[error("unsupported content-encoding `{0}`")]
    Unsupported(String),
}

/// Decodes an HTTP response payload according to a `Content-Encoding` header value
/// (supporting single or comma-chained codings applied in reverse order per RFC 9110 §8.4).
pub fn decode_body(raw: &[u8], content_encoding: Option<&str>) -> Result<Vec<u8>, EncodingError> {
    let Some(header) = content_encoding else {
        return Ok(raw.to_vec());
    };
    let codings: Vec<&str> = header
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("identity"))
        .collect();
    if codings.is_empty() || raw.is_empty() {
        return Ok(raw.to_vec());
    }

    let mut current = raw.to_vec();
    for coding in codings.into_iter().rev() {
        let lower = coding.to_ascii_lowercase();
        current = match lower.as_str() {
            "gzip" | "x-gzip" => decode_gzip(&current)?,
            "deflate" => decode_deflate(&current)?,
            "br" => decode_brotli(&current)?,
            "zstd" => decode_zstd(&current)?,
            other => return Err(EncodingError::Unsupported(other.to_owned())),
        };
    }
    Ok(current)
}

fn decode_gzip(input: &[u8]) -> Result<Vec<u8>, EncodingError> {
    let mut decoder = GzDecoder::new(input);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("gzip"),
            message: e.to_string(),
        })?;
    Ok(out)
}

fn decode_deflate(input: &[u8]) -> Result<Vec<u8>, EncodingError> {
    // Try standard zlib-wrapped deflate first (RFC 1950), then raw deflate (RFC 1951).
    let mut zlib = ZlibDecoder::new(input);
    let mut out = Vec::new();
    if zlib.read_to_end(&mut out).is_ok() {
        return Ok(out);
    }
    out.clear();
    let mut raw = DeflateDecoder::new(input);
    raw.read_to_end(&mut out)
        .map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("deflate"),
            message: e.to_string(),
        })?;
    Ok(out)
}

fn decode_brotli(input: &[u8]) -> Result<Vec<u8>, EncodingError> {
    let mut decoder = brotli::Decompressor::new(input, 4096);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("br"),
            message: e.to_string(),
        })?;
    Ok(out)
}

fn decode_zstd(input: &[u8]) -> Result<Vec<u8>, EncodingError> {
    let mut decoder =
        zstd::stream::read::Decoder::new(input).map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("zstd"),
            message: e.to_string(),
        })?;
    let mut out = Vec::new();
    // HTTP zstd limits the decoding window to 8 MiB (RFC 9659).
    decoder
        .window_log_max(23)
        .map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("zstd"),
            message: e.to_string(),
        })?;
    let mut limited = decoder.take(MAX_DECOMPRESSED_BYTES + 1);
    limited
        .read_to_end(&mut out)
        .map_err(|e| EncodingError::DecodeFailed {
            encoding: String::from("zstd"),
            message: e.to_string(),
        })?;
    if out.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return Err(EncodingError::DecodeFailed {
            encoding: String::from("zstd"),
            message: String::from("decompressed payload exceeded 64 MiB safety limit"),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zstd_chains_and_truncated_frames() -> Result<(), Box<dyn std::error::Error>> {
        let mut frames = zstd::stream::encode_all(&b"first"[..], 1)?;
        frames.extend(zstd::stream::encode_all(&b"second"[..], 1)?);
        let mut outer = flate2::read::GzEncoder::new(&frames[..], flate2::Compression::fast());
        let mut encoded = Vec::new();
        outer.read_to_end(&mut encoded)?;
        assert_eq!(decode_body(&encoded, Some("Zstd, gzip"))?, b"firstsecond");
        frames.pop();
        assert!(decode_body(&frames, Some("zstd")).is_err());
        Ok(())
    }
}
