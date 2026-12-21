//! Lightweight, zero-dependency syntax tokenizer for ops and developer code blocks (R3).
//!
//! Produces contiguous, non-overlapping UTF-8 byte spans covering the entire input
//! string so callers can map each [`SyntaxKind`] directly onto theme colors without
//! pulling in tree-sitter or syntect.

/// Semantic token class emitted by [`highlight_code`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxKind {
    /// Ordinary punctuation, whitespace, or unclassified identifiers.
    Plain,
    /// Control-flow or language keywords (`if`, `SELECT`, `fn`, `def`, `FROM`, ...).
    Keyword,
    /// Quoted string or character literals.
    String,
    /// Line or block comments.
    Comment,
    /// Numeric literals.
    Number,
    /// Shell/config variables and Runbook `{{var}}` template placeholders.
    Variable,
    /// Command-line flags and options (`-la`, `--reload`, `-Force`).
    Flag,
    /// Structured object/config keys, TOML sections, or Nginx directives.
    Key,
}

/// One contiguous UTF-8 byte span inside the highlighted source string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxSpan {
    /// Start byte offset (inclusive, always a UTF-8 char boundary).
    pub start: usize,
    /// End byte offset (exclusive, always a UTF-8 char boundary).
    pub end: usize,
    /// Semantic token class.
    pub kind: SyntaxKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    Plain,
    Shell,
    PowerShell,
    Json,
    Yaml,
    Toml,
    Sql,
    Nginx,
    Dockerfile,
    Python,
    Rust,
    JsTs,
    Go,
    Diff,
    Ini,
    Hcl,
}

fn resolve_language(lang: Option<&str>) -> Language {
    let Some(raw) = lang else {
        return Language::Plain;
    };
    let token = raw.trim().to_ascii_lowercase();
    match token.as_str() {
        "sh" | "bash" | "zsh" | "shell" | "console" | "fish" | "ash" | "dash" => Language::Shell,
        "pwsh" | "powershell" | "ps1" => Language::PowerShell,
        "json" | "jsonc" => Language::Json,
        "yaml" | "yml" => Language::Yaml,
        "toml" => Language::Toml,
        "sql" | "postgres" | "postgresql" | "mysql" | "sqlite" => Language::Sql,
        "nginx" | "conf" | "haproxy" => Language::Nginx,
        "dockerfile" | "docker" => Language::Dockerfile,
        "python" | "py" => Language::Python,
        "rust" | "rs" => Language::Rust,
        "js" | "javascript" | "jsx" | "ts" | "typescript" | "tsx" | "mjs" | "cjs" => Language::JsTs,
        "go" | "golang" => Language::Go,
        "diff" | "patch" => Language::Diff,
        "ini" | "systemd" | "service" | "unit" | "cfg" | "env" | "dotenv" | "properties" => {
            Language::Ini
        }
        "hcl" | "tf" | "terraform" => Language::Hcl,
        _ => Language::Plain,
    }
}

/// Tokenizes `code` according to `lang` into contiguous [`SyntaxSpan`]s covering
/// `0..code.len()`. Adjacent spans of the same [`SyntaxKind`] are coalesced.
#[must_use]
pub fn highlight_code(lang: Option<&str>, code: &str) -> Vec<SyntaxSpan> {
    if code.is_empty() {
        return Vec::new();
    }
    let language = resolve_language(lang);
    if language == Language::Plain {
        return vec![SyntaxSpan {
            start: 0,
            end: code.len(),
            kind: SyntaxKind::Plain,
        }];
    }

    let mut emitter = Emitter::new();
    match language {
        Language::Plain => unreachable!(),
        Language::Shell => tokenize_shell(code, &mut emitter),
        Language::PowerShell => tokenize_powershell(code, &mut emitter),
        Language::Json => tokenize_json(code, &mut emitter),
        Language::Yaml => tokenize_yaml(code, &mut emitter),
        Language::Toml => tokenize_toml(code, &mut emitter),
        Language::Sql => tokenize_sql(code, &mut emitter),
        Language::Nginx => tokenize_nginx(code, &mut emitter),
        Language::Dockerfile => tokenize_dockerfile(code, &mut emitter),
        Language::Python => tokenize_python(code, &mut emitter),
        Language::Rust => tokenize_rust(code, &mut emitter),
        Language::JsTs => tokenize_jsts(code, &mut emitter),
        Language::Go => tokenize_go(code, &mut emitter),
        Language::Diff => tokenize_diff(code, &mut emitter),
        Language::Ini => tokenize_ini(code, &mut emitter),
        Language::Hcl => tokenize_hcl(code, &mut emitter),
    }
    emitter.finish(code.len())
}

struct Emitter {
    spans: Vec<SyntaxSpan>,
    cursor: usize,
}

impl Emitter {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            cursor: 0,
        }
    }

    fn push(&mut self, start: usize, end: usize, kind: SyntaxKind) {
        if start >= end {
            return;
        }
        if start > self.cursor {
            self.push_raw(self.cursor, start, SyntaxKind::Plain);
        }
        self.push_raw(start, end, kind);
        self.cursor = end;
    }

    fn push_raw(&mut self, start: usize, end: usize, kind: SyntaxKind) {
        if start >= end {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.end == start
            && last.kind == kind
        {
            last.end = end;
            return;
        }
        self.spans.push(SyntaxSpan { start, end, kind });
    }

    fn finish(mut self, total_len: usize) -> Vec<SyntaxSpan> {
        if self.cursor < total_len {
            self.push_raw(self.cursor, total_len, SyntaxKind::Plain);
        }
        self.spans
    }
}

// ---------------------------------------------------------------------------
// Shared scanning primitives
// ---------------------------------------------------------------------------

fn is_keyword_ignore_ascii_case(word: &str, keywords: &[&str]) -> bool {
    keywords
        .iter()
        .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

fn find_eol(code: &str, start: usize) -> usize {
    code[start..]
        .find('\n')
        .map_or(code.len(), |offset| start + offset)
}

fn scan_quoted(code: &str, start: usize, quote: u8, escape: Option<u8>, multiline: bool) -> usize {
    let bytes = code.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if !multiline && b == b'\n' {
            return i;
        }
        if let Some(esc) = escape
            && b == esc
            && i + 1 < bytes.len()
        {
            i = advance_char(code, i + 1);
            continue;
        }
        if b == quote {
            return i + 1;
        }
        i = advance_char(code, i);
    }
    code.len()
}

fn scan_triple_quoted(code: &str, start: usize, quote: u8, allow_escape: bool) -> usize {
    let bytes = code.as_bytes();
    let mut i = start + 3;
    while i < bytes.len() {
        if allow_escape && bytes[i] == b'\\' && i + 1 < bytes.len() {
            i = advance_char(code, i + 1);
            continue;
        }
        if i + 2 < bytes.len()
            && bytes[i] == quote
            && bytes[i + 1] == quote
            && bytes[i + 2] == quote
        {
            return i + 3;
        }
        i = advance_char(code, i);
    }
    code.len()
}

fn scan_c_block_comment(code: &str, start: usize, nested: bool) -> usize {
    let bytes = code.as_bytes();
    let mut i = start + 2;
    let mut depth = 1usize;
    while i + 1 < bytes.len() {
        if nested && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
            continue;
        }
        i += 1;
    }
    code.len()
}

fn scan_template_var(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    if bytes.get(start) != Some(&b'{') || bytes.get(start + 1) != Some(&b'{') {
        return None;
    }
    let mut i = start + 2;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
    {
        i += 1;
    }
    if i > start + 2 && bytes.get(i) == Some(&b'}') && bytes.get(i + 1) == Some(&b'}') {
        Some(i + 2)
    } else {
        None
    }
}

fn scan_shell_var(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'{' {
        let mut i = start + 2;
        while i < bytes.len() && bytes[i] != b'}' && bytes[i] != b'\n' {
            i += 1;
        }
        return if bytes.get(i) == Some(&b'}') {
            Some(i + 1)
        } else {
            Some(i)
        };
    }
    if next.is_ascii_alphabetic() || next == b'_' {
        let mut i = start + 2;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        return Some(i);
    }
    if next.is_ascii_digit() || matches!(next, b'?' | b'#' | b'@' | b'*' | b'$' | b'!' | b'-') {
        return Some(start + 2);
    }
    None
}

fn scan_number(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let first = *bytes.get(start)?;
    if !first.is_ascii_digit() {
        return None;
    }
    let mut i = start;
    if first == b'0'
        && matches!(
            bytes.get(start + 1),
            Some(b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
        )
    {
        i += 2;
        while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
    } else {
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
        if matches!(bytes.get(i), Some(b'e' | b'E')) {
            let mut exp = i + 1;
            if matches!(bytes.get(exp), Some(b'+' | b'-')) {
                exp += 1;
            }
            if bytes.get(exp).is_some_and(u8::is_ascii_digit) {
                i = exp;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
            }
        }
    }
    // Optional numeric type suffix (e.g. `10u64`, `3.14f32`, `100n`).
    if bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
        let suffix_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let suffix = &code[suffix_start..i];
        let valid_suffix = matches!(
            suffix,
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "f32"
                | "f64"
                | "n"
        );
        if !valid_suffix {
            i = suffix_start;
        }
    }
    Some(i)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_word_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !is_ident_continue(bytes[i - 1])
}

fn is_space_or_start(bytes: &[u8], i: usize) -> bool {
    i == 0
        || matches!(
            bytes[i - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b';' | b'|' | b'&' | b'('
        )
}

fn advance_char(code: &str, i: usize) -> usize {
    code[i..]
        .chars()
        .next()
        .map_or(code.len(), |ch| i + ch.len_utf8())
}

/// Emits a double-quoted shell string while highlighting embedded `$VAR` / `${VAR}`
/// and `{{var}}` interpolations inside it.
fn emit_interpolated_double_string(
    code: &str,
    start: usize,
    escape: u8,
    emit: &mut Emitter,
) -> usize {
    let bytes = code.as_bytes();
    let mut seg_start = start;
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == escape && i + 1 < bytes.len() {
            i = advance_char(code, i + 1);
            continue;
        }
        if b == b'"' {
            emit.push(seg_start, i + 1, SyntaxKind::String);
            return i + 1;
        }
        if b == b'$'
            && let Some(end) = scan_shell_var(code, i)
        {
            emit.push(seg_start, i, SyntaxKind::String);
            emit.push(i, end, SyntaxKind::Variable);
            seg_start = end;
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(seg_start, i, SyntaxKind::String);
            emit.push(i, end, SyntaxKind::Variable);
            seg_start = end;
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
    emit.push(seg_start, code.len(), SyntaxKind::String);
    code.len()
}

// ---------------------------------------------------------------------------
// Shell / Bash / Zsh
// ---------------------------------------------------------------------------

const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
    "esac", "function", "select", "return", "exit", "export", "local", "readonly", "unset",
    "declare", "typeset", "source", "eval", "exec", "trap", "set", "shopt", "sudo", "su", "doas",
    "true", "false",
];

fn tokenize_shell(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' && is_space_or_start(bytes, i) {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(code, i, b'\'', None, true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            i = emit_interpolated_double_string(code, i, b'\\', emit);
            continue;
        }
        if b == b'$'
            && let Some(end) = scan_shell_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b == b'-'
            && is_space_or_start(bytes, i)
            && bytes
                .get(i + 1)
                .is_some_and(|&c| c == b'-' || c.is_ascii_alphabetic())
        {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_'))
            {
                end += 1;
            }
            emit.push(i, end, SyntaxKind::Flag);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            let word = &code[i..end];
            if bytes.get(end) == Some(&b'=') && is_space_or_start(bytes, i) {
                emit.push(i, end, SyntaxKind::Variable);
            } else if SHELL_KEYWORDS.contains(&word)
                && bytes
                    .get(end)
                    .is_none_or(|&c| !matches!(c, b'-' | b'/' | b'.'))
            {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_space_or_start(bytes, i)
            && let Some(end) = scan_number(code, i)
            && bytes
                .get(end)
                .is_none_or(|&c| !c.is_ascii_alphanumeric() && !matches!(c, b'_' | b'.' | b'/'))
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// PowerShell
// ---------------------------------------------------------------------------

const PWSH_KEYWORDS: &[&str] = &[
    "if", "elseif", "else", "switch", "for", "foreach", "while", "do", "until", "function",
    "filter", "param", "begin", "process", "end", "try", "catch", "finally", "throw", "return",
    "break", "continue", "exit", "in", "and", "or", "not", "true", "false", "null",
];

fn scan_pwsh_var(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    if bytes.get(start) != Some(&b'$') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'{') {
        let mut i = start + 2;
        while i < bytes.len() && bytes[i] != b'}' && bytes[i] != b'\n' {
            i += 1;
        }
        return Some(if bytes.get(i) == Some(&b'}') {
            i + 1
        } else {
            i
        });
    }
    let next = *bytes.get(start + 1)?;
    if next.is_ascii_alphabetic() || next == b'_' || next == b'?' || next == b'^' || next == b'$' {
        let mut i = start + 2;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b':'))
        {
            i += 1;
        }
        return Some(i);
    }
    None
}

fn tokenize_powershell(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' && bytes.get(i + 1) == Some(&b'#') {
            let mut end = i + 2;
            let mut closed = false;
            while end + 1 < bytes.len() {
                if bytes[end] == b'#' && bytes[end + 1] == b'>' {
                    end += 2;
                    closed = true;
                    break;
                }
                end = advance_char(code, end);
            }
            if !closed {
                end = code.len();
            }
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'#' {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(code, i, b'\'', None, true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            i = emit_interpolated_double_string(code, i, b'`', emit);
            continue;
        }
        if b == b'$'
            && let Some(end) = scan_pwsh_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b == b'-'
            && is_space_or_start(bytes, i)
            && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
        {
            let mut end = i + 2;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            emit.push(i, end, SyntaxKind::Flag);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if is_keyword_ignore_ascii_case(&code[i..end], PWSH_KEYWORDS) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// JSON / JSONC
// ---------------------------------------------------------------------------

fn tokenize_json(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, false);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(code, i, b'"', Some(b'\\'), false);
            let mut look = end;
            while look < bytes.len() && matches!(bytes[look], b' ' | b'\t' | b'\r' | b'\n') {
                look += 1;
            }
            let kind = if bytes.get(look) == Some(&b':') {
                SyntaxKind::Key
            } else {
                SyntaxKind::String
            };
            emit.push(i, end, kind);
            i = end;
            continue;
        }
        if (b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
            && is_word_boundary_before(bytes, i)
        {
            let num_start = if b == b'-' { i + 1 } else { i };
            if let Some(end) = scan_number(code, num_start) {
                emit.push(i, end, SyntaxKind::Number);
                i = end;
                continue;
            }
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if matches!(&code[i..end], "true" | "false" | "null") {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

fn tokenize_yaml(code: &str, emit: &mut Emitter) {
    let mut offset = 0;
    for raw_line in code.split_inclusive('\n') {
        let line = raw_line
            .strip_suffix('\n')
            .unwrap_or(raw_line)
            .strip_suffix('\r')
            .unwrap_or_else(|| raw_line.strip_suffix('\n').unwrap_or(raw_line));
        tokenize_yaml_line(line, offset, emit);
        offset += raw_line.len();
    }
}

fn tokenize_yaml_line(line: &str, base: usize, emit: &mut Emitter) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return;
    }
    if bytes[i] == b'#' {
        emit.push(base + i, base + line.len(), SyntaxKind::Comment);
        return;
    }
    // Skip list item bullet `- ` before checking for a mapping key.
    if bytes[i] == b'-' && matches!(bytes.get(i + 1), Some(b' ' | b'\t')) {
        i += 2;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
    }
    // Check for `key:` at mapping position.
    if let Some((key_start, key_end, colon_pos)) = find_yaml_key(line, i) {
        emit.push(base + key_start, base + key_end, SyntaxKind::Key);
        i = colon_pos + 1;
    }
    // Scan value tokens on the remainder of the line.
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t')) {
            emit.push(base + i, base + line.len(), SyntaxKind::Comment);
            return;
        }
        if b == b'\'' {
            let end = scan_quoted(line, i, b'\'', None, false);
            emit.push(base + i, base + end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(line, i, b'"', Some(b'\\'), false);
            emit.push(base + i, base + end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(line, i)
        {
            emit.push(base + i, base + end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b == b'$'
            && let Some(end) = scan_shell_var(line, i)
        {
            emit.push(base + i, base + end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if (b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
            && is_word_boundary_before(bytes, i)
        {
            let num_start = if b == b'-' { i + 1 } else { i };
            if let Some(end) = scan_number(line, num_start)
                && bytes
                    .get(end)
                    .is_none_or(|&c| matches!(c, b' ' | b'\t' | b',' | b']' | b'}' | b'#'))
            {
                emit.push(base + i, base + end, SyntaxKind::Number);
                i = end;
                continue;
            }
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if is_keyword_ignore_ascii_case(
                &line[i..end],
                &["true", "false", "null", "yes", "no", "on", "off"],
            ) && bytes
                .get(end)
                .is_none_or(|&c| matches!(c, b' ' | b'\t' | b',' | b']' | b'}' | b'#'))
            {
                emit.push(base + i, base + end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(line, i);
    }
}

fn find_yaml_key(line: &str, start: usize) -> Option<(usize, usize, usize)> {
    let bytes = line.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    if bytes[start] == b'"' || bytes[start] == b'\'' {
        let quote = bytes[start];
        let esc = (quote == b'"').then_some(b'\\');
        let end = scan_quoted(line, start, quote, esc, false);
        if bytes.get(end) == Some(&b':') && matches!(bytes.get(end + 1), None | Some(b' ' | b'\t'))
        {
            return Some((start, end, end));
        }
        return None;
    }
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b':' && matches!(bytes.get(i + 1), None | Some(b' ' | b'\t')) {
            let key_end = line[start..i].trim_end().len() + start;
            if key_end > start {
                return Some((start, key_end, i));
            }
            return None;
        }
        if matches!(b, b'#' | b'"' | b'\'' | b'[' | b'{' | b',') {
            return None;
        }
        i = advance_char(line, i);
    }
    None
}

// ---------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------

fn tokenize_toml(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut at_line_start = true;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            at_line_start = true;
            i += 1;
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        if b == b'#' {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            at_line_start = false;
            continue;
        }
        if at_line_start && b == b'[' {
            let is_array = bytes.get(i + 1) == Some(&b'[');
            let inner_start = i + if is_array { 2 } else { 1 };
            let eol = find_eol(code, i);
            if let Some(close_rel) = code[inner_start..eol].find(']') {
                let inner_end = inner_start + close_rel;
                emit.push(inner_start, inner_end, SyntaxKind::Key);
                i = inner_end
                    + if is_array && bytes.get(inner_end + 1) == Some(&b']') {
                        2
                    } else {
                        1
                    };
                at_line_start = false;
                continue;
            }
        }
        if at_line_start {
            let eol = find_eol(code, i);
            if let Some(eq_rel) = find_toml_assignment(&code[i..eol]) {
                let key_end = i + code[i..i + eq_rel].trim_end().len();
                emit.push(i, key_end, SyntaxKind::Key);
                i += eq_rel + 1;
                at_line_start = false;
                continue;
            }
        }
        at_line_start = false;
        if b == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
            let end = scan_triple_quoted(code, i, b'"', true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'\'' && bytes.get(i + 1) == Some(&b'\'') && bytes.get(i + 2) == Some(&b'\'') {
            let end = scan_triple_quoted(code, i, b'\'', false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(code, i, b'"', Some(b'\\'), false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(code, i, b'\'', None, false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if (b.is_ascii_digit()
            || (matches!(b, b'+' | b'-') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
            && is_word_boundary_before(bytes, i)
        {
            let num_start = if matches!(b, b'+' | b'-') { i + 1 } else { i };
            if let Some(end) = scan_number(code, num_start) {
                emit.push(i, end, SyntaxKind::Number);
                i = end;
                continue;
            }
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if matches!(&code[i..end], "true" | "false") {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

fn find_toml_assignment(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'=' {
            return (i > 0).then_some(i);
        }
        if b == b'"' || b == b'\'' {
            let esc = (b == b'"').then_some(b'\\');
            i = scan_quoted(slice, i, b, esc, false);
            continue;
        }
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' ' | b'\t') {
            i += 1;
            continue;
        }
        return None;
    }
    None
}

// ---------------------------------------------------------------------------
// SQL
// ---------------------------------------------------------------------------

const SQL_KEYWORDS: &[&str] = &[
    "select",
    "from",
    "where",
    "and",
    "or",
    "not",
    "in",
    "is",
    "null",
    "as",
    "on",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "outer",
    "cross",
    "group",
    "by",
    "order",
    "asc",
    "desc",
    "having",
    "limit",
    "offset",
    "distinct",
    "all",
    "union",
    "intersect",
    "except",
    "insert",
    "into",
    "values",
    "update",
    "set",
    "delete",
    "create",
    "alter",
    "drop",
    "truncate",
    "table",
    "index",
    "view",
    "database",
    "schema",
    "if",
    "exists",
    "primary",
    "key",
    "foreign",
    "references",
    "unique",
    "default",
    "check",
    "constraint",
    "begin",
    "commit",
    "rollback",
    "transaction",
    "grant",
    "revoke",
    "explain",
    "analyze",
    "case",
    "when",
    "then",
    "else",
    "end",
    "like",
    "ilike",
    "between",
    "true",
    "false",
    "with",
    "returning",
    "conflict",
    "do",
    "nothing",
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "coalesce",
    "cast",
];

fn tokenize_sql(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, false);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'\'' {
            let mut end = i + 1;
            while end < bytes.len() {
                if bytes[end] == b'\'' {
                    if bytes.get(end + 1) == Some(&b'\'') {
                        end += 2;
                        continue;
                    }
                    end += 1;
                    break;
                }
                end += 1;
            }
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' || b == b'`' {
            let end = scan_quoted(code, i, b, None, false);
            emit.push(i, end, SyntaxKind::Key);
            i = end;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if matches!(b, b':' | b'$' | b'@')
            && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)
            && is_word_boundary_before(bytes, i)
        {
            let mut end = i + 2;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if is_keyword_ignore_ascii_case(&code[i..end], SQL_KEYWORDS) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Nginx / Conf
// ---------------------------------------------------------------------------

const NGINX_KEYWORDS: &[&str] = &[
    "on",
    "off",
    "default_server",
    "ssl",
    "http2",
    "permanent",
    "redirect",
    "break",
    "last",
    "if",
    "set",
    "return",
];

fn tokenize_nginx(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut expect_directive = true;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            expect_directive = false;
            continue;
        }
        if matches!(b, b'\n' | b';' | b'{' | b'}') {
            expect_directive = true;
            i += 1;
            continue;
        }
        if b == b'#' {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(code, i, b'\'', Some(b'\\'), false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            expect_directive = false;
            continue;
        }
        if b == b'"' {
            i = emit_interpolated_double_string(code, i, b'\\', emit);
            expect_directive = false;
            continue;
        }
        if b == b'$'
            && let Some(end) = scan_shell_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            expect_directive = false;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && (is_ident_continue(bytes[end]) || bytes[end] == b'-') {
                end += 1;
            }
            let word = &code[i..end];
            if expect_directive {
                emit.push(i, end, SyntaxKind::Key);
                expect_directive = false;
            } else if NGINX_KEYWORDS.contains(&word) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            expect_directive = false;
            continue;
        }
        expect_directive = false;
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Dockerfile
// ---------------------------------------------------------------------------

const DOCKERFILE_INSTRUCTIONS: &[&str] = &[
    "from",
    "run",
    "cmd",
    "label",
    "maintainer",
    "expose",
    "env",
    "add",
    "copy",
    "entrypoint",
    "volume",
    "user",
    "workdir",
    "arg",
    "onbuild",
    "stopsignal",
    "healthcheck",
    "shell",
];

fn tokenize_dockerfile(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut at_line_start = true;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            at_line_start = true;
            i += 1;
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        if b == b'#' && (at_line_start || is_space_or_start(bytes, i)) {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            at_line_start = false;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(code, i, b'\'', None, false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            at_line_start = false;
            continue;
        }
        if b == b'"' {
            i = emit_interpolated_double_string(code, i, b'\\', emit);
            at_line_start = false;
            continue;
        }
        if b == b'$'
            && let Some(end) = scan_shell_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            at_line_start = false;
            continue;
        }
        if b == b'{'
            && let Some(end) = scan_template_var(code, i)
        {
            emit.push(i, end, SyntaxKind::Variable);
            i = end;
            at_line_start = false;
            continue;
        }
        if b == b'-'
            && is_space_or_start(bytes, i)
            && bytes
                .get(i + 1)
                .is_some_and(|&c| c == b'-' || c.is_ascii_alphabetic())
        {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_'))
            {
                end += 1;
            }
            emit.push(i, end, SyntaxKind::Flag);
            i = end;
            at_line_start = false;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            let word = &code[i..end];
            if (at_line_start && is_keyword_ignore_ascii_case(word, DOCKERFILE_INSTRUCTIONS))
                || word.eq_ignore_ascii_case("as")
            {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            at_line_start = false;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            at_line_start = false;
            continue;
        }
        at_line_start = false;
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield", "match", "case",
];

fn tokenize_python(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        // Optional string prefix `r`, `f`, `b`, `u` (up to 2 chars) before `'` or `"`.
        if matches!(b, b'r' | b'R' | b'f' | b'F' | b'b' | b'B' | b'u' | b'U')
            && is_word_boundary_before(bytes, i)
        {
            let mut q = i + 1;
            if q < bytes.len()
                && matches!(
                    bytes[q],
                    b'r' | b'R' | b'f' | b'F' | b'b' | b'B' | b'u' | b'U'
                )
            {
                q += 1;
            }
            if matches!(bytes.get(q), Some(b'"' | b'\'')) {
                let quote = bytes[q];
                let end = if bytes.get(q + 1) == Some(&quote) && bytes.get(q + 2) == Some(&quote) {
                    scan_triple_quoted(code, q, quote, true)
                } else {
                    scan_quoted(code, q, quote, Some(b'\\'), false)
                };
                emit.push(i, end, SyntaxKind::String);
                i = end;
                continue;
            }
        }
        if b == b'"' || b == b'\'' {
            let end = if bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b) {
                scan_triple_quoted(code, i, b, true)
            } else {
                scan_quoted(code, i, b, Some(b'\\'), false)
            };
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'@' && is_space_or_start(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && (is_ident_continue(bytes[end]) || bytes[end] == b'.') {
                end += 1;
            }
            if end > i + 1 {
                emit.push(i, end, SyntaxKind::Key);
                i = end;
                continue;
            }
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if PYTHON_KEYWORDS.contains(&&code[i..end]) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

fn scan_rust_raw_string(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let mut i = start;
    if bytes.get(i) == Some(&b'b') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(code.len())
}

fn tokenize_rust(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, true);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if (b == b'r' || b == b'b')
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_rust_raw_string(code, i)
        {
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(code, i, b'"', Some(b'\\'), true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'\'' {
            // Distinguish char literal (`'a'`, `'\n'`) from lifetime (`'a`, `'static`).
            if bytes.get(i + 1) == Some(&b'\\') {
                let end = scan_quoted(code, i, b'\'', Some(b'\\'), false);
                emit.push(i, end, SyntaxKind::String);
                i = end;
                continue;
            }
            if let Some(ch) = code[i + 1..].chars().next() {
                let after_ch = i + 1 + ch.len_utf8();
                if bytes.get(after_ch) == Some(&b'\'') {
                    emit.push(i, after_ch + 1, SyntaxKind::String);
                    i = after_ch + 1;
                    continue;
                }
            }
            if bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
                let mut end = i + 2;
                while end < bytes.len() && is_ident_continue(bytes[end]) {
                    end += 1;
                }
                emit.push(i, end, SyntaxKind::Variable);
                i = end;
                continue;
            }
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if RUST_KEYWORDS.contains(&&code[i..end]) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// JavaScript / TypeScript
// ---------------------------------------------------------------------------

const JSTS_KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "from",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "keyof",
    "let",
    "namespace",
    "new",
    "null",
    "of",
    "private",
    "protected",
    "public",
    "readonly",
    "return",
    "satisfies",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

fn tokenize_jsts(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, false);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(code, i, b, Some(b'\\'), false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'`' {
            let end = scan_quoted(code, i, b'`', Some(b'\\'), true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if JSTS_KEYWORDS.contains(&&code[i..end]) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Go
// ---------------------------------------------------------------------------

const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "false",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "iota",
    "map",
    "nil",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "true",
    "type",
    "var",
];

fn tokenize_go(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, false);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(code, i, b, Some(b'\\'), false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b == b'`' {
            let end = scan_quoted(code, i, b'`', None, true);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && is_ident_continue(bytes[end]) {
                end += 1;
            }
            if GO_KEYWORDS.contains(&&code[i..end]) {
                emit.push(i, end, SyntaxKind::Keyword);
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

// ---------------------------------------------------------------------------
// Unified Diff / Patch
// ---------------------------------------------------------------------------

fn tokenize_diff(code: &str, emit: &mut Emitter) {
    let mut offset = 0;
    for raw_line in code.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let end = offset + line.len();
        if line.starts_with("@@") {
            emit.push(offset, end, SyntaxKind::Key);
        } else if line.starts_with("diff ")
            || line.starts_with("index ")
            || line.starts_with("+++ ")
            || line.starts_with("--- ")
        {
            emit.push(offset, end, SyntaxKind::Keyword);
        } else if line.starts_with('+') {
            emit.push(offset, end, SyntaxKind::String);
        } else if line.starts_with('-') {
            emit.push(offset, end, SyntaxKind::Flag);
        } else if line.starts_with("\\ No newline") {
            emit.push(offset, end, SyntaxKind::Comment);
        }
        offset += raw_line.len();
    }
}

// ---------------------------------------------------------------------------
// INI / systemd / dotenv
// ---------------------------------------------------------------------------

fn tokenize_ini(code: &str, emit: &mut Emitter) {
    let mut offset = 0;
    for raw_line in code.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() {
            if matches!(bytes[i], b'#' | b';') {
                emit.push(offset + i, offset + line.len(), SyntaxKind::Comment);
            } else if bytes[i] == b'[' {
                if let Some(close) = line[i..].find(']') {
                    emit.push(offset + i, offset + i + close + 1, SyntaxKind::Keyword);
                }
            } else if let Some(eq) = line[i..].find('=') {
                let key_end = line[i..i + eq].trim_end().len();
                if key_end > 0 {
                    emit.push(offset + i, offset + i + key_end, SyntaxKind::Key);
                }
                let val_start = i + eq + 1;
                let mut v = val_start;
                while v < bytes.len() && matches!(bytes[v], b' ' | b'\t') {
                    v += 1;
                }
                if v < bytes.len() {
                    if matches!(bytes[v], b'"' | b'\'') {
                        let end = scan_quoted(line, v, bytes[v], Some(b'\\'), false);
                        emit.push(offset + v, offset + end, SyntaxKind::String);
                    } else if matches!(
                        line[v..].trim().to_ascii_lowercase().as_str(),
                        "true" | "false" | "yes" | "no" | "on" | "off"
                    ) {
                        emit.push(
                            offset + v,
                            offset + line.trim_end().len(),
                            SyntaxKind::Keyword,
                        );
                    } else if bytes[v].is_ascii_digit()
                        && scan_number(line, v) == Some(line.trim_end().len())
                    {
                        emit.push(
                            offset + v,
                            offset + line.trim_end().len(),
                            SyntaxKind::Number,
                        );
                    } else {
                        emit.push(
                            offset + v,
                            offset + line.trim_end().len(),
                            SyntaxKind::String,
                        );
                    }
                }
            }
        }
        offset += raw_line.len();
    }
}

// ---------------------------------------------------------------------------
// HCL / Terraform
// ---------------------------------------------------------------------------

const HCL_KEYWORDS: &[&str] = &[
    "resource",
    "data",
    "variable",
    "output",
    "locals",
    "module",
    "provider",
    "terraform",
    "dynamic",
    "for_each",
    "for",
    "in",
    "if",
    "true",
    "false",
    "null",
];

fn tokenize_hcl(code: &str, emit: &mut Emitter) {
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' || (b == b'/' && bytes.get(i + 1) == Some(&b'/')) {
            let end = find_eol(code, i);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = scan_c_block_comment(code, i, false);
            emit.push(i, end, SyntaxKind::Comment);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(code, i, b'"', Some(b'\\'), false);
            emit.push(i, end, SyntaxKind::String);
            i = end;
            continue;
        }
        if b.is_ascii_digit()
            && is_word_boundary_before(bytes, i)
            && let Some(end) = scan_number(code, i)
        {
            emit.push(i, end, SyntaxKind::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) && is_word_boundary_before(bytes, i) {
            let mut end = i + 1;
            while end < bytes.len() && (is_ident_continue(bytes[end]) || bytes[end] == b'-') {
                end += 1;
            }
            let word = &code[i..end];
            if HCL_KEYWORDS.contains(&word) {
                emit.push(i, end, SyntaxKind::Keyword);
            } else {
                let mut look = end;
                while look < bytes.len() && matches!(bytes[look], b' ' | b'\t') {
                    look += 1;
                }
                if bytes.get(look) == Some(&b'=') && bytes.get(look + 1) != Some(&b'=') {
                    emit.push(i, end, SyntaxKind::Key);
                }
            }
            i = end;
            continue;
        }
        i = advance_char(code, i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_spans_cover_entire_input(lang: Option<&str>, code: &str) -> Vec<SyntaxSpan> {
        let spans = highlight_code(lang, code);
        if code.is_empty() {
            assert!(spans.is_empty());
            return spans;
        }
        let mut expected = 0;
        let mut prev_kind = None;
        for span in &spans {
            assert_eq!(span.start, expected, "gap or overlap for {lang:?}");
            assert!(span.start < span.end, "empty span for {lang:?}");
            assert!(code.is_char_boundary(span.start));
            assert!(code.is_char_boundary(span.end));
            assert_ne!(prev_kind, Some(span.kind), "adjacent spans not merged");
            expected = span.end;
            prev_kind = Some(span.kind);
        }
        assert_eq!(
            expected,
            code.len(),
            "spans did not cover input for {lang:?}"
        );
        spans
    }

    fn has_token(code: &str, spans: &[SyntaxSpan], text: &str, kind: SyntaxKind) -> bool {
        spans
            .iter()
            .any(|s| s.kind == kind && &code[s.start..s.end] == text)
    }

    #[test]
    fn highlights_shell_and_powershell_ops_commands() {
        let sh = "# restart\nsudo systemctl restart {{service}} --no-pager -l\nENV_VAR=\"hello $USER\"\necho 42";
        for lang in ["sh", "bash", "zsh", "shell"] {
            let spans = assert_spans_cover_entire_input(Some(lang), sh);
            assert!(has_token(sh, &spans, "# restart", SyntaxKind::Comment));
            assert!(has_token(sh, &spans, "sudo", SyntaxKind::Keyword));
            assert!(has_token(sh, &spans, "{{service}}", SyntaxKind::Variable));
            assert!(has_token(sh, &spans, "--no-pager", SyntaxKind::Flag));
            assert!(has_token(sh, &spans, "-l", SyntaxKind::Flag));
            assert!(has_token(sh, &spans, "ENV_VAR", SyntaxKind::Variable));
            assert!(has_token(sh, &spans, "$USER", SyntaxKind::Variable));
            assert!(has_token(sh, &spans, "42", SyntaxKind::Number));
        }

        let ps = "<# block #>\nIf ($env:PATH) { Restart-Service -Force -Name \"{{svc}}\" }";
        for lang in ["pwsh", "powershell"] {
            let spans = assert_spans_cover_entire_input(Some(lang), ps);
            assert!(has_token(ps, &spans, "<# block #>", SyntaxKind::Comment));
            assert!(has_token(ps, &spans, "If", SyntaxKind::Keyword));
            assert!(has_token(ps, &spans, "$env:PATH", SyntaxKind::Variable));
            assert!(has_token(ps, &spans, "-Force", SyntaxKind::Flag));
            assert!(has_token(ps, &spans, "{{svc}}", SyntaxKind::Variable));
        }

        // Closed PowerShell block comment followed by a single trailing byte at EOF
        // must not swallow that trailing token.
        let ps_eof = "<# ok #>1";
        let spans = assert_spans_cover_entire_input(Some("pwsh"), ps_eof);
        assert!(has_token(ps_eof, &spans, "<# ok #>", SyntaxKind::Comment));
        assert!(has_token(ps_eof, &spans, "1", SyntaxKind::Number));
        let ps_unclosed = "<# unclosed";
        let spans = assert_spans_cover_entire_input(Some("pwsh"), ps_unclosed);
        assert!(has_token(
            ps_unclosed,
            &spans,
            "<# unclosed",
            SyntaxKind::Comment
        ));
    }

    #[test]
    fn highlights_json_yaml_and_toml_configs() {
        let json = r#"{"host": "10.0.0.1", "port": 22, "enabled": true}"#;
        let spans = assert_spans_cover_entire_input(Some("json"), json);
        assert!(has_token(json, &spans, "\"host\"", SyntaxKind::Key));
        assert!(has_token(json, &spans, "\"10.0.0.1\"", SyntaxKind::String));
        assert!(has_token(json, &spans, "22", SyntaxKind::Number));
        assert!(has_token(json, &spans, "true", SyntaxKind::Keyword));

        let yaml = "# cluster\nservices:\n  - name: \"api\"\n    replicas: 3\n    enabled: true\n    host: {{host}}";
        let spans = assert_spans_cover_entire_input(Some("yaml"), yaml);
        assert!(has_token(yaml, &spans, "# cluster", SyntaxKind::Comment));
        assert!(has_token(yaml, &spans, "services", SyntaxKind::Key));
        assert!(has_token(yaml, &spans, "name", SyntaxKind::Key));
        assert!(has_token(yaml, &spans, "\"api\"", SyntaxKind::String));
        assert!(has_token(yaml, &spans, "3", SyntaxKind::Number));
        assert!(has_token(yaml, &spans, "true", SyntaxKind::Keyword));
        assert!(has_token(yaml, &spans, "{{host}}", SyntaxKind::Variable));

        let toml = "# cfg\n[server]\nport = 8080\ntls = true\nname = \"prod\"";
        let spans = assert_spans_cover_entire_input(Some("toml"), toml);
        assert!(has_token(toml, &spans, "# cfg", SyntaxKind::Comment));
        assert!(has_token(toml, &spans, "server", SyntaxKind::Key));
        assert!(has_token(toml, &spans, "port", SyntaxKind::Key));
        assert!(has_token(toml, &spans, "8080", SyntaxKind::Number));
        assert!(has_token(toml, &spans, "true", SyntaxKind::Keyword));
        assert!(has_token(toml, &spans, "\"prod\"", SyntaxKind::String));
    }

    #[test]
    fn highlights_sql_nginx_dockerfile_python_rust_jsts_and_go() {
        let sql = "-- query\nSELECT \"id\", COUNT(*) FROM users WHERE status = 'active' AND id = :uid LIMIT 10;";
        let spans = assert_spans_cover_entire_input(Some("sql"), sql);
        assert!(has_token(sql, &spans, "-- query", SyntaxKind::Comment));
        assert!(has_token(sql, &spans, "SELECT", SyntaxKind::Keyword));
        assert!(has_token(sql, &spans, "\"id\"", SyntaxKind::Key));
        assert!(has_token(sql, &spans, "'active'", SyntaxKind::String));
        assert!(has_token(sql, &spans, ":uid", SyntaxKind::Variable));
        assert!(has_token(sql, &spans, "10", SyntaxKind::Number));

        let nginx = "server {\n  listen 443 ssl;\n  proxy_pass http://$upstream/{{backend}};\n}";
        let spans = assert_spans_cover_entire_input(Some("nginx"), nginx);
        assert!(has_token(nginx, &spans, "server", SyntaxKind::Key));
        assert!(has_token(nginx, &spans, "listen", SyntaxKind::Key));
        assert!(has_token(nginx, &spans, "443", SyntaxKind::Number));
        assert!(has_token(nginx, &spans, "ssl", SyntaxKind::Keyword));
        assert!(has_token(nginx, &spans, "$upstream", SyntaxKind::Variable));
        assert!(has_token(
            nginx,
            &spans,
            "{{backend}}",
            SyntaxKind::Variable
        ));

        let docker = "FROM rust:1.99 AS builder\nCOPY --from=builder /app /app\nRUN echo $PORT";
        let spans = assert_spans_cover_entire_input(Some("dockerfile"), docker);
        assert!(has_token(docker, &spans, "FROM", SyntaxKind::Keyword));
        assert!(has_token(docker, &spans, "AS", SyntaxKind::Keyword));
        assert!(has_token(docker, &spans, "--from", SyntaxKind::Flag));
        assert!(has_token(docker, &spans, "$PORT", SyntaxKind::Variable));

        let py = "@cache\ndef check(n):\n    # 中文注释\n    return f\"v={n}\" if n > 0 else None";
        let spans = assert_spans_cover_entire_input(Some("python"), py);
        assert!(has_token(py, &spans, "@cache", SyntaxKind::Key));
        assert!(has_token(py, &spans, "def", SyntaxKind::Keyword));
        assert!(has_token(py, &spans, "# 中文注释", SyntaxKind::Comment));
        assert!(has_token(py, &spans, "f\"v={n}\"", SyntaxKind::String));

        let rs =
            "/* /* nested */ */\npub fn ok<'a>(x: &'a str) -> u64 { let _ = r#\"hi\"#; 42u64 }";
        let spans = assert_spans_cover_entire_input(Some("rust"), rs);
        assert!(has_token(
            rs,
            &spans,
            "/* /* nested */ */",
            SyntaxKind::Comment
        ));
        assert!(has_token(rs, &spans, "pub", SyntaxKind::Keyword));
        assert!(has_token(rs, &spans, "'a", SyntaxKind::Variable));
        assert!(has_token(rs, &spans, "r#\"hi\"#", SyntaxKind::String));
        assert!(has_token(rs, &spans, "42u64", SyntaxKind::Number));

        let ts = "export const port: number = 3000; // ok\nconst msg = `hi`;";
        let spans = assert_spans_cover_entire_input(Some("ts"), ts);
        assert!(has_token(ts, &spans, "export", SyntaxKind::Keyword));
        assert!(has_token(ts, &spans, "const", SyntaxKind::Keyword));
        assert!(has_token(ts, &spans, "3000", SyntaxKind::Number));
        assert!(has_token(ts, &spans, "// ok", SyntaxKind::Comment));
        assert!(has_token(ts, &spans, "`hi`", SyntaxKind::String));

        let go = "package main\nfunc main() { const n = 7; _ = `raw` }";
        let spans = assert_spans_cover_entire_input(Some("go"), go);
        assert!(has_token(go, &spans, "package", SyntaxKind::Keyword));
        assert!(has_token(go, &spans, "func", SyntaxKind::Keyword));
        assert!(has_token(go, &spans, "7", SyntaxKind::Number));
        assert!(has_token(go, &spans, "`raw`", SyntaxKind::String));
    }

    #[test]
    fn handles_unknown_language_empty_input_unicode_and_unclosed_literals_without_panicking() {
        assert!(assert_spans_cover_entire_input(None, "").is_empty());
        let plain = assert_spans_cover_entire_input(None, "plain text");
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].kind, SyntaxKind::Plain);

        let weird = "中文 \"unclosed $VAR\n'also unclosed\n/* never closed";
        let escaped_utf8_cases = [
            weird,
            "echo \"C:\\日志\"",
            "\"\\中文\" \"`中文\" '''\\中文''' \"\"\"\\中文\"\"\"",
            "\"\\🚀\" \"`🚀\" '\\🚀'",
        ];
        for lang in [
            Some("sh"),
            Some("bash"),
            Some("zsh"),
            Some("pwsh"),
            Some("json"),
            Some("yaml"),
            Some("toml"),
            Some("sql"),
            Some("nginx"),
            Some("dockerfile"),
            Some("py"),
            Some("rs"),
            Some("ts"),
            Some("go"),
            Some("diff"),
            Some("ini"),
            Some("systemd"),
            Some("hcl"),
            Some("unknown"),
        ] {
            for sample in escaped_utf8_cases {
                let _ = assert_spans_cover_entire_input(lang, sample);
            }
        }
    }

    #[test]
    fn highlights_diff_ini_systemd_and_hcl_ops_snippets() {
        let diff = "diff --git a/nginx.conf b/nginx.conf\n@@ -1,2 +1,2 @@\n-worker_processes 1;\n+worker_processes auto;\n";
        let spans = assert_spans_cover_entire_input(Some("diff"), diff);
        assert!(has_token(diff, &spans, "@@ -1,2 +1,2 @@", SyntaxKind::Key));
        assert!(has_token(
            diff,
            &spans,
            "-worker_processes 1;",
            SyntaxKind::Flag
        ));
        assert!(has_token(
            diff,
            &spans,
            "+worker_processes auto;",
            SyntaxKind::String
        ));

        let systemd = "[Service]\n# comment\nRestart=always\nLimitNOFILE=65535\n";
        let spans = assert_spans_cover_entire_input(Some("systemd"), systemd);
        assert!(has_token(systemd, &spans, "[Service]", SyntaxKind::Keyword));
        assert!(has_token(systemd, &spans, "# comment", SyntaxKind::Comment));
        assert!(has_token(systemd, &spans, "Restart", SyntaxKind::Key));
        assert!(has_token(systemd, &spans, "65535", SyntaxKind::Number));

        let hcl = "resource \"aws_instance\" \"web\" {\n  count = 2\n  # web nodes\n}\n";
        let spans = assert_spans_cover_entire_input(Some("terraform"), hcl);
        assert!(has_token(hcl, &spans, "resource", SyntaxKind::Keyword));
        assert!(has_token(
            hcl,
            &spans,
            "\"aws_instance\"",
            SyntaxKind::String
        ));
        assert!(has_token(hcl, &spans, "count", SyntaxKind::Key));
        assert!(has_token(hcl, &spans, "2", SyntaxKind::Number));
    }
}
