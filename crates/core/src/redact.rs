//! Shared secret redaction engine for MCP tool outputs, SFTP text reads,
//! built-in AI tool cards, and persistent audit logs (R3, R8, R9, R11).
//!
//! Unlike single-line audit sanitization, [`redact_sensitive_text`] preserves
//! line breaks, indentation, and JSON structure while scrubbing:
//! * explicitly provided extra secret tokens (such as the active MCP Bearer Token);
//! * PEM private key blocks (`-----BEGIN ... PRIVATE KEY-----`);
//! * `Bearer <token>` and `Authorization: Basic <token>` headers;
//! * known API/token formats (`shl_mcp_*`, `sk-*`, `ghp_*`/`gho_*`/`ghu_*`/`ghs_*`/`ghr_*`/`github_pat_*`,
//!   `glpat-*`, `AKIA...`/`ASIA...`, `xox[baprs]-*`, `AIza...`);
//! * inline key/value secret assignments (`password`, `passwd`, `passphrase`,
//!   `secret`, `token`, `api_key`, `access_key`, `private_key`, etc.);
//! * URL userinfo passwords (`scheme://user:<password>@host`), keeping the user;
//! * command-line basic credentials (`-u user:<password>`, `--user user:<password>`).

use crate::SecretString;

/// Replacement marker substituted for redacted secret material.
pub const REDACTED_PLACEHOLDER: &str = "<redacted>";

/// Result returned by [`redact_sensitive_text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactResult {
    /// Text with all detected secrets replaced by [`REDACTED_PLACEHOLDER`].
    pub text: String,
    /// Whether one or more secret spans were scrubbed.
    pub redacted: bool,
    /// Number of secret spans replaced by [`REDACTED_PLACEHOLDER`].
    pub count: usize,
}

/// Redacts sensitive tokens, private keys, and inline credential assignments from
/// `input` while preserving newlines and surrounding structure (R3, R8, R9).
#[must_use]
pub fn redact_sensitive_text(input: &str, extra_tokens: &[&str]) -> RedactResult {
    if input.is_empty() {
        return RedactResult {
            text: String::new(),
            redacted: false,
            count: 0,
        };
    }

    let mut current = input.to_owned();
    let mut count = 0usize;

    // 1. Scrub explicit caller-supplied secrets (e.g. active MCP Bearer Token).
    for &secret in extra_tokens {
        if !secret.is_empty() && current.contains(secret) {
            count += current.matches(secret).count();
            current = current.replace(secret, REDACTED_PLACEHOLDER);
        }
    }

    // 2. Scrub multiline or single-line PEM private key blocks.
    let (after_pem, pem_count) = scrub_pem_private_keys(&current);
    if pem_count > 0 {
        current = after_pem;
        count += pem_count;
    }

    // 3. Process line by line to preserve exact line endings (`\n` / `\r\n`).
    let mut out = String::with_capacity(current.len());
    for segment in current.split_inclusive('\n') {
        let (line_body, line_ending) = if let Some(stripped) = segment.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = segment.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (segment, "")
        };
        let (clean_line, line_count) = scrub_line(line_body);
        count += line_count;
        out.push_str(&clean_line);
        out.push_str(line_ending);
    }

    RedactResult {
        text: out,
        redacted: count > 0,
        count,
    }
}

/// Convenience wrapper for [`redact_sensitive_text`] accepting an optional [`SecretString`].
#[must_use]
pub fn redact_sensitive_text_with_secret(
    input: &str,
    active_token: Option<&SecretString>,
) -> RedactResult {
    match active_token {
        Some(secret) => redact_sensitive_text(input, &[secret.expose()]),
        None => redact_sensitive_text(input, &[]),
    }
}

fn scrub_pem_private_keys(input: &str) -> (String, usize) {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let mut count = 0usize;

    while let Some(start) = rest.find("-----BEGIN ") {
        let after_begin = &rest[start..];
        let Some(header_end_rel) = after_begin.find("-----") else {
            break;
        };
        let after_first = &after_begin[header_end_rel + 5..];
        let Some(second_marker_rel) = after_first.find("-----") else {
            break;
        };
        let label = &after_first[..second_marker_rel];
        if label.to_ascii_uppercase().contains("PRIVATE KEY") {
            result.push_str(&rest[..start]);
            result.push_str(REDACTED_PLACEHOLDER);
            count += 1;
            let after_header = &after_first[second_marker_rel + 5..];
            if let Some(end_begin) = after_header.find("-----END ") {
                let tail = &after_header[end_begin + 9..];
                if let Some(end_finish) = tail.find("-----") {
                    rest = &tail[end_finish + 5..];
                    continue;
                }
            }
            // Unclosed PEM private key block: redact through end of input.
            return (result, count);
        }
        let advance = start + 11;
        result.push_str(&rest[..advance]);
        rest = &rest[advance..];
    }

    if count == 0 {
        return (String::new(), 0);
    }
    result.push_str(rest);
    (result, count)
}

fn scrub_line(line: &str) -> (String, usize) {
    let (step1, c1) = scrub_auth_schemes(line);
    let (step2, c2) = scrub_inline_assignments(&step1);
    let (step3, c3) = scrub_known_token_patterns(&step2);
    let (step4, c4) = scrub_url_userinfo(&step3);
    let (step5, c5) = scrub_cli_user_credentials(&step4);
    (step5, c1 + c2 + c3 + c4 + c5)
}

/// Scrubs the password in URL userinfo (`scheme://user:password@host`), keeping
/// the scheme, the user name and the host so the context stays readable.
fn scrub_url_userinfo(line: &str) -> (String, usize) {
    let mut out = String::with_capacity(line.len());
    let mut count = 0usize;
    let mut rest = line;

    while let Some(sep) = rest.find("://") {
        let head = &rest[..sep];
        let scheme_len = head
            .bytes()
            .rev()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
            .count();
        let scheme = &head[head.len() - scheme_len..];
        let authority_start = sep + 3;
        let after = &rest[authority_start..];
        let authority_len = after
            .char_indices()
            .find(|&(_, ch)| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '/' | '?' | '#' | '"' | '\'' | '<' | '>' | '`' | ',' | ';'
                    )
            })
            .map_or(after.len(), |(idx, _)| idx);
        let authority = &after[..authority_len];

        let valid_scheme = scheme
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic());
        if valid_scheme && let Some(at) = authority.rfind('@') {
            let userinfo = &authority[..at];
            if let Some(colon) = userinfo.find(':') {
                let password = &userinfo[colon + 1..];
                if !password.is_empty() && password != REDACTED_PLACEHOLDER {
                    let password_start = authority_start + colon + 1;
                    out.push_str(&rest[..password_start]);
                    out.push_str(REDACTED_PLACEHOLDER);
                    count += 1;
                    rest = &rest[authority_start + at..];
                    continue;
                }
            }
        }
        out.push_str(&rest[..authority_start]);
        rest = &rest[authority_start..];
    }
    out.push_str(rest);
    (out, count)
}

/// Scrubs basic credentials passed as `-u user:password`, `--user user:password`,
/// `--user=user:password` or `--proxy-user user:password` (curl, wget and friends).
/// Purely numeric pairs such as `-u 1000:1000` (uid:gid) are left alone.
fn scrub_cli_user_credentials(line: &str) -> (String, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut count = 0usize;

    while i < len {
        let prev_is_space = i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t';
        if prev_is_space && bytes[i] == b'-' {
            let flag_end = line[i..]
                .find(|ch: char| ch.is_whitespace() || ch == '=')
                .map_or(len, |rel| i + rel);
            let flag = &line[i..flag_end];
            if matches!(flag, "-u" | "--user" | "--proxy-user" | "-U") && flag_end < len {
                let val_start = if bytes[flag_end] == b'=' {
                    flag_end + 1
                } else {
                    skip_hspace(bytes, flag_end)
                };
                if val_start < len {
                    let (inner_start, quote) =
                        if bytes[val_start] == b'"' || bytes[val_start] == b'\'' {
                            (val_start + 1, Some(bytes[val_start]))
                        } else {
                            (val_start, None)
                        };
                    let inner_end = match quote {
                        Some(q) => find_closing_quote(bytes, inner_start, q).unwrap_or(len),
                        None => scan_unquoted_value_end(line, inner_start),
                    };
                    let value = &line[inner_start.min(inner_end)..inner_end];
                    if let Some(colon) = value.find(':') {
                        let user = &value[..colon];
                        let password = &value[colon + 1..];
                        let numeric_pair = !user.is_empty()
                            && user.bytes().all(|b| b.is_ascii_digit())
                            && password.bytes().all(|b| b.is_ascii_digit());
                        if !password.is_empty() && password != REDACTED_PLACEHOLDER && !numeric_pair
                        {
                            let password_start = inner_start + colon + 1;
                            out.push_str(&line[i..password_start]);
                            out.push_str(REDACTED_PLACEHOLDER);
                            count += 1;
                            i = inner_end;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, count)
}

/// Scrubs `Bearer <token>` and `Authorization: Basic <token>` (unquoted or quoted,
/// failing closed on unclosed/truncated quotes) while preserving spacing.
fn scrub_auth_schemes(line: &str) -> (String, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut count = 0usize;

    while i < len {
        let prev_is_boundary = i == 0 || !is_ident_byte(bytes[i - 1]);
        if prev_is_boundary {
            // Match `Bearer <token>` (case-insensitive).
            if let Some(after_bearer) = match_ascii_ci_word(bytes, i, b"bearer") {
                let ws_end = skip_hspace(bytes, after_bearer);
                if ws_end > after_bearer
                    && ws_end < len
                    && let Some(next_i) = scrub_auth_token_value(line, bytes, i, ws_end, &mut out)
                {
                    count += 1;
                    i = next_i;
                    continue;
                }
            }
            // Match `Authorization: Basic <token>` (case-insensitive).
            if let Some(after_auth) = match_ascii_ci_word(bytes, i, b"authorization") {
                let mut pos = skip_hspace(bytes, after_auth);
                if pos < len && (bytes[pos] == b':' || bytes[pos] == b'=') {
                    pos = skip_hspace(bytes, pos + 1);
                    if let Some(after_basic) = match_ascii_ci_word(bytes, pos, b"basic") {
                        let ws_end = skip_hspace(bytes, after_basic);
                        if ws_end > after_basic
                            && ws_end < len
                            && let Some(next_i) =
                                scrub_auth_token_value(line, bytes, i, ws_end, &mut out)
                        {
                            count += 1;
                            i = next_i;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, count)
}

fn scrub_auth_token_value(
    line: &str,
    bytes: &[u8],
    prefix_start: usize,
    val_start: usize,
    out: &mut String,
) -> Option<usize> {
    if bytes[val_start] == b'"' || bytes[val_start] == b'\'' {
        let quote = bytes[val_start];
        if let Some(close_pos) = find_closing_quote(bytes, val_start + 1, quote) {
            let inner = &line[val_start + 1..close_pos];
            if should_redact_value(inner, true) {
                out.push_str(&line[prefix_start..=val_start]);
                out.push_str(REDACTED_PLACEHOLDER);
                out.push(quote as char);
                return Some(close_pos + 1);
            }
            return None;
        }
        // Unclosed/truncated quoted auth value: fail closed through end-of-line.
        let inner = &line[val_start + 1..];
        if should_redact_value(inner, true) {
            out.push_str(&line[prefix_start..=val_start]);
            out.push_str(REDACTED_PLACEHOLDER);
            return Some(bytes.len());
        }
        return None;
    }

    let val_end = scan_unquoted_value_end(line, val_start);
    let val = &line[val_start..val_end];
    if !val.is_empty() && val != REDACTED_PLACEHOLDER {
        out.push_str(&line[prefix_start..val_start]);
        out.push_str(REDACTED_PLACEHOLDER);
        return Some(val_end);
    }
    None
}

/// Scrubs inline `key=value`, `key: value`, and `"key": "value"` assignments
/// when `key` identifies a credential or secret.
fn scrub_inline_assignments(line: &str) -> (String, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut count = 0usize;

    while i < len {
        // Optional opening quote around a JSON/YAML key name.
        let key_quote = if bytes[i] == b'"' || bytes[i] == b'\'' {
            Some(bytes[i])
        } else {
            None
        };
        let key_start = if key_quote.is_some() { i + 1 } else { i };
        let prev_ok = i == 0 || !is_key_byte(bytes[i - 1]);

        if prev_ok && key_start < len && is_key_start_byte(bytes[key_start]) {
            let mut key_end = key_start;
            while key_end < len && is_key_byte(bytes[key_end]) {
                key_end += 1;
            }
            let key = &line[key_start..key_end];
            let mut sep_pos = key_end;
            let quote_closed = match key_quote {
                Some(q) => {
                    if sep_pos < len && bytes[sep_pos] == q {
                        sep_pos += 1;
                        true
                    } else {
                        false
                    }
                }
                None => true,
            };

            if quote_closed && is_sensitive_key(&key.to_ascii_lowercase()) {
                let after_ws = skip_hspace(bytes, sep_pos);
                if after_ws < len && (bytes[after_ws] == b'=' || bytes[after_ws] == b':') {
                    let sep_byte = bytes[after_ws];
                    // Avoid `==`, `!=`, `:=` or URL schemes like `https://`.
                    let is_comparison =
                        sep_byte == b'=' && after_ws + 1 < len && bytes[after_ws + 1] == b'=';
                    let is_url_scheme = sep_byte == b':'
                        && after_ws + 2 < len
                        && bytes[after_ws + 1] == b'/'
                        && bytes[after_ws + 2] == b'/';
                    if !is_comparison && !is_url_scheme {
                        let val_start = skip_hspace(bytes, after_ws + 1);
                        if val_start < len {
                            if bytes[val_start] == b'"' || bytes[val_start] == b'\'' {
                                let quote = bytes[val_start];
                                if let Some(close_pos) =
                                    find_closing_quote(bytes, val_start + 1, quote)
                                {
                                    let inner = &line[val_start + 1..close_pos];
                                    if should_redact_value(inner, true) {
                                        out.push_str(&line[i..=val_start]);
                                        out.push_str(REDACTED_PLACEHOLDER);
                                        out.push(quote as char);
                                        count += 1;
                                        i = close_pos + 1;
                                        continue;
                                    }
                                } else {
                                    // Unclosed/truncated quoted value: fail closed through end-of-line.
                                    let inner = &line[val_start + 1..];
                                    if should_redact_value(inner, true) {
                                        out.push_str(&line[i..=val_start]);
                                        out.push_str(REDACTED_PLACEHOLDER);
                                        count += 1;
                                        i = len;
                                        continue;
                                    }
                                }
                            } else {
                                let val_end = scan_unquoted_value_end(line, val_start);
                                let raw_val = &line[val_start..val_end];
                                // If `Authorization: Bearer <redacted>` was already scrubbed, skip.
                                if !raw_val.eq_ignore_ascii_case("bearer")
                                    && !raw_val.eq_ignore_ascii_case("basic")
                                    && should_redact_value(raw_val, false)
                                {
                                    out.push_str(&line[i..val_start]);
                                    out.push_str(REDACTED_PLACEHOLDER);
                                    count += 1;
                                    i = val_end;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }

        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, count)
}

/// Scrubs known credential token formats anywhere in `line`.
fn scrub_known_token_patterns(line: &str) -> (String, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut count = 0usize;

    while i < len {
        let prev_boundary = i == 0 || !is_token_byte(bytes[i - 1]);
        if prev_boundary && let Some(match_end) = match_known_token_at(line, i) {
            out.push_str(REDACTED_PLACEHOLDER);
            count += 1;
            i = match_end;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, count)
}

fn match_known_token_at(line: &str, start: usize) -> Option<usize> {
    let rest = &line[start..];

    // Shellune MCP Bearer Tokens (`shl_mcp_...`).
    if let Some(after) = rest.strip_prefix("shl_mcp_") {
        let tail_len = scan_token_chars(after);
        if tail_len >= 4 {
            return Some(start + "shl_mcp_".len() + tail_len);
        }
    }

    // OpenAI / Anthropic / Stripe-style `sk-...` tokens (e.g. `sk-proj-...`, `sk-ant-...`).
    if let Some(after) = rest.strip_prefix("sk-") {
        let tail_len = scan_token_chars(after);
        if tail_len >= 12 {
            return Some(start + "sk-".len() + tail_len);
        }
    }

    // GitHub classic & fine-grained PATs.
    for prefix in ["github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_"] {
        if let Some(after) = rest.strip_prefix(prefix) {
            let tail_len = scan_token_chars(after);
            if tail_len >= 16 {
                return Some(start + prefix.len() + tail_len);
            }
        }
    }

    // GitLab personal access tokens (`glpat-...`).
    if let Some(after) = rest.strip_prefix("glpat-") {
        let tail_len = scan_token_chars(after);
        if tail_len >= 12 {
            return Some(start + "glpat-".len() + tail_len);
        }
    }

    // Slack tokens (`xoxb-...`, `xoxp-...`, `xoxa-...`, `xoxr-...`, `xoxs-...`).
    for prefix in ["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-"] {
        if let Some(after) = rest.strip_prefix(prefix) {
            let tail_len = scan_token_chars(after);
            if tail_len >= 10 {
                return Some(start + prefix.len() + tail_len);
            }
        }
    }

    // AWS Access Key IDs (`AKIA[0-9A-Z]{16}` or `ASIA[0-9A-Z]{16}`).
    if (rest.starts_with("AKIA") || rest.starts_with("ASIA")) && rest.len() >= 20 {
        let candidate = &rest.as_bytes()[..20];
        let valid_body = candidate[4..]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let next_is_boundary = rest.as_bytes().get(20).is_none_or(|&b| !is_token_byte(b));
        if valid_body && next_is_boundary {
            return Some(start + 20);
        }
    }

    // Google API keys (`AIza[0-9A-Za-z_-]{35}`).
    if let Some(after) = rest.strip_prefix("AIza") {
        let tail_len = scan_token_chars(after);
        if tail_len >= 35 {
            return Some(start + 4 + tail_len);
        }
    }

    None
}

fn scan_token_chars(s: &str) -> usize {
    s.bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        .count()
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_key_start_byte(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn skip_hspace(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    pos
}

fn match_ascii_ci_word(bytes: &[u8], start: usize, word_lower: &[u8]) -> Option<usize> {
    let end = start + word_lower.len();
    if end > bytes.len() {
        return None;
    }
    for (offset, &expected) in word_lower.iter().enumerate() {
        if bytes[start + offset].to_ascii_lowercase() != expected {
            return None;
        }
    }
    if end < bytes.len() && is_ident_byte(bytes[end]) {
        return None;
    }
    Some(end)
}

fn find_closing_quote(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let mut i = start;
    let mut escaped = false;
    while i < bytes.len() {
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if bytes[i] == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if bytes[i] == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_unquoted_value_end(line: &str, start: usize) -> usize {
    let mut end = start;
    for ch in line[start..].chars() {
        if ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | ']' | '}' | '"' | '\'') {
            break;
        }
        end += ch.len_utf8();
    }
    end
}

fn should_redact_value(value: &str, quoted: bool) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == REDACTED_PLACEHOLDER {
        return false;
    }
    if !quoted
        && (trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("null")
            || trimmed.eq_ignore_ascii_case("none"))
    {
        return false;
    }
    true
}

fn is_sensitive_key(key_lower: &str) -> bool {
    if matches!(
        key_lower,
        "password"
            | "passwd"
            | "passphrase"
            | "token"
            | "bearer"
            | "secret"
            | "api_key"
            | "apikey"
            | "api-key"
            | "access_key"
            | "access-key"
            | "access_token"
            | "access-token"
            | "refresh_token"
            | "refresh-token"
            | "auth_token"
            | "auth-token"
            | "client_secret"
            | "client-secret"
            | "secret_key"
            | "secret-key"
            | "secret_access_key"
            | "secret-access-key"
            | "authorization"
            | "private_key"
            | "private-key"
            | "shellune_mcp_token"
    ) {
        return true;
    }
    const SUFFIXES: &[&str] = &[
        "_password",
        "-password",
        "_passwd",
        "-passwd",
        "_passphrase",
        "-passphrase",
        "_secret",
        "-secret",
        "_token",
        "-token",
        "_api_key",
        "-api-key",
        "_apikey",
        "_access_key",
        "-access-key",
        "_private_key",
        "-private-key",
        "_secret_key",
        "-secret-key",
    ];
    SUFFIXES.iter().any(|suffix| key_lower.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_reports_no_redaction() {
        let result = redact_sensitive_text("ls -la\ncd /tmp\n", &[]);
        assert_eq!(result.text, "ls -la\ncd /tmp\n");
        assert!(!result.redacted);
        assert_eq!(result.count, 0);
        assert_eq!(redact_sensitive_text("", &["x"]).count, 0);
    }

    #[test]
    fn count_tracks_every_scrubbed_span() {
        let input = "export DB_PASSWORD=hunter2\n\
                     curl -H 'Authorization: Bearer abcdef123456'\n\
                     key ghp_ABCDEFGHIJKLMNOPQRSTUV and ghp_ZYXWVUTSRQPONMLKJIHG\n";
        let result = redact_sensitive_text(input, &[]);
        assert!(result.redacted);
        assert_eq!(result.count, 4, "{}", result.text);
        assert_eq!(result.text.matches(REDACTED_PLACEHOLDER).count(), 4);
        assert_eq!(result.text.lines().count(), 3);
    }

    #[test]
    fn count_includes_extra_tokens_and_pem_blocks() {
        let input = "tok=xyzzy-not-a-key? no: plain mysecretvalue twice mysecretvalue\n\
                     -----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
        let result = redact_sensitive_text(input, &["mysecretvalue"]);
        assert_eq!(result.count, 3, "{}", result.text);
        assert!(!result.text.contains("mysecretvalue"));
        assert!(!result.text.contains("AAAA"));
    }

    #[test]
    fn url_passwords_are_redacted_but_user_and_host_stay() {
        let cases = [
            (
                "git clone https://bob:s3cretPass@github.com/x/y.git",
                "git clone https://bob:<redacted>@github.com/x/y.git",
            ),
            (
                "fetch http://bob:pw@example.com:8080/a",
                "fetch http://bob:<redacted>@example.com:8080/a",
            ),
            (
                "DATABASE_URL=postgres://admin:hunter2@db:5432/app",
                "DATABASE_URL=postgres://admin:<redacted>@db:5432/app",
            ),
            (
                "mysql://root:toor@localhost/db",
                "mysql://root:<redacted>@localhost/db",
            ),
            (
                "redis://:only-pass@cache:6379",
                "redis://:<redacted>@cache:6379",
            ),
            (
                "psql 'postgresql://u:p@ss@h/db' and amqp://g:guest@mq",
                "psql 'postgresql://u:<redacted>@h/db' and amqp://g:<redacted>@mq",
            ),
        ];
        for (input, expected) in cases {
            let result = redact_sensitive_text(input, &[]);
            assert_eq!(result.text, expected, "input: {input}");
            assert_eq!(
                result.count,
                expected.matches(REDACTED_PLACEHOLDER).count(),
                "input: {input}"
            );
            assert!(result.redacted);
        }
    }

    #[test]
    fn urls_without_a_password_are_left_alone() {
        for input in [
            "https://host:8080/path",
            "user@host",
            "ssh git@github.com",
            "ssh://git@github.com:22/repo.git",
            "https://example.com/a:b@c",
            "https://example.com/?q=a:b@c",
            "file:///tmp/a:b@c",
            "http://user:@host/",
            "see ://a:b@c",
        ] {
            let result = redact_sensitive_text(input, &[]);
            assert_eq!(result.text, input);
            assert_eq!(result.count, 0, "input: {input}");
        }
    }

    #[test]
    fn url_password_already_scrubbed_is_not_counted_twice() {
        let result =
            redact_sensitive_text("https://x:ghp_ABCDEFGHIJKLMNOPQRSTUV@github.com/r", &[]);
        assert_eq!(result.text, "https://x:<redacted>@github.com/r");
        assert_eq!(result.count, 1);
    }

    #[test]
    fn cli_user_passwords_are_redacted() {
        let cases = [
            (
                "curl -u bob:s3cret https://x",
                "curl -u bob:<redacted> https://x",
            ),
            (
                "curl --user 'bob:two words' https://x",
                "curl --user 'bob:<redacted>' https://x",
            ),
            (
                "curl --user=bob:pw https://x",
                "curl --user=bob:<redacted> https://x",
            ),
            (
                "curl --proxy-user p:q -U a:b x",
                "curl --proxy-user p:<redacted> -U a:<redacted> x",
            ),
        ];
        for (input, expected) in cases {
            let result = redact_sensitive_text(input, &[]);
            assert_eq!(result.text, expected, "input: {input}");
            assert_eq!(
                result.count,
                expected.matches(REDACTED_PLACEHOLDER).count(),
                "input: {input}"
            );
        }
    }

    #[test]
    fn cli_user_flags_without_a_password_are_left_alone() {
        for input in [
            "curl -u bob https://x",
            "docker run -u 1000:1000 img",
            "ps -u root",
            "sort -u file",
            "curl -u bob: https://x",
            "echo a-u b:c",
        ] {
            let result = redact_sensitive_text(input, &[]);
            assert_eq!(result.text, input);
            assert_eq!(result.count, 0, "input: {input}");
        }
    }

    #[test]
    fn with_secret_wrapper_matches_explicit_token_call() {
        let secret = SecretString::new("shl_mcp_example_token_value".to_owned());
        let input = "token is shl_mcp_example_token_value";
        let wrapped = redact_sensitive_text_with_secret(input, Some(&secret));
        assert_eq!(
            wrapped,
            redact_sensitive_text(input, &["shl_mcp_example_token_value"])
        );
        assert_eq!(wrapped.count, 1);
        assert_eq!(
            redact_sensitive_text_with_secret("plain", None),
            redact_sensitive_text("plain", &[])
        );
    }
}
