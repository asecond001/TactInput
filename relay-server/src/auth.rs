use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::config::AuthMode;

type HmacSha256 = Hmac<Sha256>;

/// Maximum length of an opaque room or device identifier.
pub const MAX_IDENTIFIER_LEN: usize = 128;

/// HTTP header carrying the Unix timestamp (seconds) for HMAC auth.
pub const HEADER_RELAY_TIMESTAMP: &str = "x-relay-timestamp";
/// HTTP header carrying the lowercase hex HMAC-SHA256 signature for HMAC auth.
pub const HEADER_RELAY_SIGNATURE: &str = "x-relay-signature";

/// Validate that a room or device identifier is non-empty, <= 128 chars,
/// and consists strictly of URL-safe ASCII `[A-Za-z0-9_-]`.
pub fn is_valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Compute the canonical hex-encoded HMAC-SHA256 signature for room authentication:
/// `hex(HMAC-SHA256(secret, "{room_id}:{timestamp_secs}"))`.
pub fn compute_room_hmac(secret: &[u8], room_id: &str, timestamp_secs: u64) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(room_id.as_bytes());
    mac.update(b":");
    mac.update(timestamp_secs.to_string().as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Authentication failure reason (kept opaque in HTTP responses to avoid oracle leaks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    MissingCredentials,
    InvalidCredentials,
    ExpiredTimestamp,
}

/// Verify optional WebSocket upgrade credentials against the configured [`AuthMode`].
pub fn verify_request_auth(
    auth: &AuthMode,
    room_id: &str,
    headers: &HeaderMap,
    query_token: Option<&str>,
    query_ts: Option<u64>,
    query_sig: Option<&str>,
    now_secs: u64,
) -> Result<(), AuthError> {
    match auth {
        AuthMode::Disabled => Ok(()),
        AuthMode::StaticToken(expected) => {
            let provided = extract_bearer_token(headers)
                .or(query_token)
                .ok_or(AuthError::MissingCredentials)?;
            if constant_time_str_eq(provided, expected) {
                Ok(())
            } else {
                Err(AuthError::InvalidCredentials)
            }
        }
        AuthMode::HmacSha256 {
            secret,
            max_skew_secs,
        } => {
            let ts = extract_header_u64(headers, HEADER_RELAY_TIMESTAMP)
                .or(query_ts)
                .ok_or(AuthError::MissingCredentials)?;
            let sig_hex = extract_header_str(headers, HEADER_RELAY_SIGNATURE)
                .or(query_sig)
                .ok_or(AuthError::MissingCredentials)?;

            if now_secs.abs_diff(ts) > *max_skew_secs {
                return Err(AuthError::ExpiredTimestamp);
            }

            let sig_bytes = hex::decode(sig_hex).map_err(|_| AuthError::InvalidCredentials)?;
            let mut mac =
                HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts keys of any length");
            mac.update(room_id.as_bytes());
            mac.update(b":");
            mac.update(ts.to_string().as_bytes());
            mac.verify_slice(&sig_bytes)
                .map_err(|_| AuthError::InvalidCredentials)
        }
    }
}

/// Hash both inputs with SHA-256 and compare the 32-byte digests in constant time
/// so neither token content nor token length is leaked via timing side channels.
fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    bool::from(da.ct_eq(&db))
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let mut parts = raw.splitn(2, ' ');
    let scheme = parts.next()?;
    let token = parts.next()?.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Some(token)
    } else {
        None
    }
}

fn extract_header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)?
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    extract_header_str(headers, name)?.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn identifier_validation() {
        assert!(is_valid_identifier("room-1"));
        assert!(is_valid_identifier("aB09_-Z"));
        assert!(is_valid_identifier(&"a".repeat(128)));

        assert!(!is_valid_identifier(""));
        assert!(!is_valid_identifier(&"a".repeat(129)));
        assert!(!is_valid_identifier("room/evil"));
        assert!(!is_valid_identifier("room with space"));
        assert!(!is_valid_identifier("../etc"));
    }

    #[test]
    fn static_token_accepts_header_or_query() {
        let mode = AuthMode::StaticToken("my-secret-token".to_owned());

        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer my-secret-token"),
        );
        assert_eq!(
            verify_request_auth(&mode, "room1", &headers, None, None, None, 1_000),
            Ok(())
        );

        let empty = HeaderMap::new();
        assert_eq!(
            verify_request_auth(
                &mode,
                "room1",
                &empty,
                Some("my-secret-token"),
                None,
                None,
                1_000
            ),
            Ok(())
        );

        assert_eq!(
            verify_request_auth(&mode, "room1", &empty, Some("wrong"), None, None, 1_000),
            Err(AuthError::InvalidCredentials)
        );
        assert_eq!(
            verify_request_auth(&mode, "room1", &empty, None, None, None, 1_000),
            Err(AuthError::MissingCredentials)
        );
    }

    #[test]
    fn hmac_auth_validates_room_timestamp_and_signature() {
        let secret = b"relay-hmac-key";
        let mode = AuthMode::HmacSha256 {
            secret: secret.to_vec(),
            max_skew_secs: 300,
        };
        let now = 1_700_000_000;
        let sig = compute_room_hmac(secret, "room-alpha", now - 10);

        let mut headers = HeaderMap::new();
        headers.insert(
            HEADER_RELAY_TIMESTAMP,
            HeaderValue::from_str(&(now - 10).to_string()).unwrap(),
        );
        headers.insert(HEADER_RELAY_SIGNATURE, HeaderValue::from_str(&sig).unwrap());

        assert_eq!(
            verify_request_auth(&mode, "room-alpha", &headers, None, None, None, now),
            Ok(())
        );

        // Signature for room-alpha must not validate for room-beta.
        assert_eq!(
            verify_request_auth(&mode, "room-beta", &headers, None, None, None, now),
            Err(AuthError::InvalidCredentials)
        );

        // Query param fallback works too.
        let empty = HeaderMap::new();
        assert_eq!(
            verify_request_auth(
                &mode,
                "room-alpha",
                &empty,
                None,
                Some(now - 10),
                Some(&sig),
                now
            ),
            Ok(())
        );

        // Expired timestamp rejected.
        let old_sig = compute_room_hmac(secret, "room-alpha", now - 301);
        assert_eq!(
            verify_request_auth(
                &mode,
                "room-alpha",
                &empty,
                None,
                Some(now - 301),
                Some(&old_sig),
                now
            ),
            Err(AuthError::ExpiredTimestamp)
        );
    }
}
