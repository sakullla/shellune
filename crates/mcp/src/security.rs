//! Transport security primitives for the local MCP Server (R7, R11):
//!
//! * Strict `127.0.0.1` loopback bind validation;
//! * Cryptographically random Bearer Token generation;
//! * Constant-time Bearer Token verification (length- and content-blind);
//! * Strict `Origin` and `Host` header validation to block browser DNS rebinding;
//! * Strict loopback URL validation for the `stdio` bridge client.

use std::hint::black_box;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use sha2::{Digest as _, Sha256};
use shellune_core::SecretString;

use crate::error::McpServerError;

/// Prefix for generated Shellune MCP Bearer Tokens.
const TOKEN_PREFIX: &str = "shl_mcp_";

/// Number of random bytes encoded into each generated Bearer Token (256 bits).
const TOKEN_RANDOM_BYTES: usize = 32;

/// Validates that `addr` binds strictly to IPv4 loopback `127.0.0.1` (R7).
///
/// Any non-loopback address (`0.0.0.0`, LAN IPs, non-loopback IPv6) and even
/// IPv6 `::1` are rejected so the local server listens exclusively on `127.0.0.1`.
///
/// # Errors
///
/// Returns [`McpServerError::NonLoopbackBind`] if `addr.ip()` is not `127.0.0.1`.
pub fn validate_loopback_bind(addr: SocketAddr) -> Result<SocketAddr, McpServerError> {
    if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(McpServerError::NonLoopbackBind { addr });
    }
    Ok(addr)
}

/// Generates a fresh, cryptographically random Bearer Token with 256 bits of entropy.
///
/// # Errors
///
/// Returns [`McpServerError::RandomUnavailable`] if the OS CSPRNG fails.
pub fn generate_token() -> Result<SecretString, McpServerError> {
    let mut bytes = [0u8; TOKEN_RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| McpServerError::RandomUnavailable {
        reason: error.to_string(),
    })?;
    let mut encoded = String::with_capacity(TOKEN_PREFIX.len() + TOKEN_RANDOM_BYTES * 2);
    encoded.push_str(TOKEN_PREFIX);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(SecretString::new(encoded))
}

/// Constant-time comparison of two UTF-8 token byte slices.
///
/// Hashes both inputs with SHA-256 and compares the fixed 32-byte digests with
/// an unshort-circuited XOR fold so neither byte prefix nor length differences
/// exit early. An empty expected token never matches.
#[must_use]
pub fn constant_time_token_eq(provided: &[u8], expected: &[u8]) -> bool {
    if expected.is_empty() {
        return false;
    }
    let provided_digest = Sha256::digest(provided);
    let expected_digest = Sha256::digest(expected);
    let mut diff: u8 = 0;
    for (&lhs, &rhs) in provided_digest.iter().zip(expected_digest.iter()) {
        diff |= black_box(lhs ^ rhs);
    }
    let len_diff = provided.len() ^ expected.len();
    black_box(diff) == 0 && black_box(len_diff) == 0
}

/// Verifies an HTTP `Authorization` header against `expected` in constant time (R7).
///
/// Accepts `Bearer <token>` (case-insensitive `Bearer` scheme per RFC 7235).
/// Rejects missing headers, non-Bearer schemes, empty tokens, or tokens with
/// trailing whitespace/extra segments.
#[must_use]
pub fn verify_bearer_header(header: Option<&str>, expected: &SecretString) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    // Single space + exact token; reject embedded whitespace or extra parameters.
    let token = rest.trim_start_matches(' ');
    if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    constant_time_token_eq(token.as_bytes(), expected.expose().as_bytes())
}

/// Validates an HTTP `Origin` header to block browser DNS rebinding attacks (R7).
///
/// * Absent `Origin` is allowed (CLI clients, desktop MCP clients, `stdio` bridge).
/// * Present `Origin` must be strictly `http(s)://127.0.0.1[:port]`,
///   `http(s)://localhost[:port]`, or `http(s)://[::1][:port]`, with no userinfo,
///   path, query, or fragment.
/// * `"null"`, `file://`, external domains, look-alike domains such as
///   `http://127.0.0.1.evil.com` or `http://localhost.evil.com`, and non-loopback
///   IPs are rejected.
#[must_use]
pub fn is_allowed_origin(origin: Option<&str>) -> bool {
    let Some(raw) = origin else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some(authority) = strip_http_scheme(trimmed) else {
        return false;
    };
    // An Origin header must never contain path, query, fragment, userinfo, or spaces.
    if authority.is_empty()
        || authority.contains(['/', '?', '#', '@', '\\'])
        || authority.bytes().any(|b| b.is_ascii_whitespace())
    {
        return false;
    }
    is_loopback_authority(authority)
}

/// Validates an HTTP `Host` header against DNS rebinding (R7).
///
/// Absent `Host` is tolerated for minimal HTTP/1.0 callers; when present it must
/// name a loopback host (`127.0.0.1`, `localhost`, or `[::1]`) with optional port.
#[must_use]
pub fn is_allowed_host_header(host: Option<&str>) -> bool {
    let Some(raw) = host else {
        return true;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['/', '?', '#', '@', '\\'])
        || trimmed.bytes().any(|b| b.is_ascii_whitespace())
    {
        return false;
    }
    is_loopback_authority(trimmed)
}

/// Checks whether a full endpoint URL targets a loopback address (`127.0.0.1`,
/// `localhost`, or `[::1]`) over `http://` or `https://`.
///
/// Used by the `stdio` bridge so it never transmits the local Bearer Token to a
/// non-loopback host.
#[must_use]
pub fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = strip_http_scheme(trimmed) else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains(['@', '\\'])
        || authority.bytes().any(|b| b.is_ascii_whitespace())
    {
        return false;
    }
    is_loopback_authority(authority)
}

/// Checks whether `url` strictly targets IPv4 loopback `http://127.0.0.1[:port][/...]`.
///
/// Used by [`crate::probe_local_mcp_endpoint`] so local self-tests never trigger
/// DNS lookups or transmit the Bearer Token off `127.0.0.1`.
#[must_use]
pub fn is_ipv4_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
    {
        return false;
    }
    let rest = &trimmed[7..];
    if rest.is_empty() {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains(['@', '\\'])
        || authority.bytes().any(|b| b.is_ascii_whitespace())
    {
        return false;
    }
    match authority.split_once(':') {
        Some((host, port_str)) => host == "127.0.0.1" && parse_valid_port(port_str),
        None => authority == "127.0.0.1",
    }
}

fn strip_http_scheme(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    if bytes
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
    {
        Some(&value[7..])
    } else if bytes
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
    {
        Some(&value[8..])
    } else {
        None
    }
}

fn is_loopback_authority(authority: &str) -> bool {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_host, rest)) = after_open.split_once(']') else {
            return false;
        };
        if ipv6_host != "::1" {
            return false;
        }
        return validate_optional_port(rest);
    }

    let (host, rest) = match authority.split_once(':') {
        Some((h, port_part)) => (h, Some(port_part)),
        None => (authority, None),
    };
    let host_allowed = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost");
    if !host_allowed {
        return false;
    }
    match rest {
        None => true,
        Some(port_str) => parse_valid_port(port_str),
    }
}

fn validate_optional_port(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let Some(port_str) = rest.strip_prefix(':') else {
        return false;
    };
    parse_valid_port(port_str)
}

fn parse_valid_port(port_str: &str) -> bool {
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|port| port > 0)
}
