//! A small, dependency-free Markdown reader for AI replies and runbook notes.
//!
//! The application draws assistant replies and note bodies from the blocks this
//! module returns. It understands the subset people actually write in those places -
//! headings, paragraphs, bullet/numbered/task lists, GFM tables, quotes, rules, fenced
//! code and common inline marks (code, strong, emphasis, strikethrough, links, including
//! nested inline formatting) - and leaves everything else as the text it was. Two
//! promises hold for every input:
//!
//! * fenced code is found with exactly the rules of [`extract_code_blocks`], so a
//!   [`MdBlock::Code`] carries the same [`NoteCodeBlock::index`] the rest of the
//!   application already uses for "insert" and "run" (and an unclosed fence, as in a
//!   reply that is still streaming, runs to the end of the text);
//! * no visible character is dropped: syntax that is not recognised stays in the text,
//!   and only the delimiters of recognised syntax are taken away.
//!
//! [`extract_code_blocks`]: crate::extract_code_blocks

use crate::note::{
    NoteCodeBlock, find_task_checkbox_byte_offset, is_closing_fence, parse_opening_fence,
    strip_up_to_three_spaces,
};

/// Maximum nesting depth for recursive inline formatting so adversarial input
/// cannot overflow the stack.
const MAX_INLINE_DEPTH: usize = 8;

/// Horizontal alignment of a GFM table column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableAlign {
    /// Left-aligned (`---` or `:---`).
    #[default]
    Left,
    /// Center-aligned (`:---:`).
    Center,
    /// Right-aligned (`---:`).
    Right,
}

/// One run of inline text inside a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdInline {
    /// Plain text, which may contain line breaks.
    Text(String),
    /// `` `code` ``: drawn in the code face.
    Code(String),
    /// `**strong**` or `__strong__`, which may hold nested inline marks.
    Strong(Vec<MdInline>),
    /// `*emphasis*` or `_emphasis_`, which may hold nested inline marks.
    Emphasis(Vec<MdInline>),
    /// `~~strikethrough~~`, which may hold nested inline marks.
    Strike(Vec<MdInline>),
    /// `[text](url)`: formatted label inlines and target address.
    Link {
        /// The formatted words of the link.
        inlines: Vec<MdInline>,
        /// Where the link points.
        url: String,
    },
    /// `![alt](url)`: safe image reference (never auto-fetched).
    Image {
        /// Alternative description text (may be empty).
        alt: String,
        /// Validated safe image URL or relative path.
        url: String,
    },
}

impl MdInline {
    /// Appends the plain words of this inline (without Markdown marks) to `out`.
    pub fn append_plain_text(&self, out: &mut String) {
        match self {
            Self::Text(text) | Self::Code(text) => out.push_str(text),
            Self::Strong(inlines)
            | Self::Emphasis(inlines)
            | Self::Strike(inlines)
            | Self::Link { inlines, .. } => {
                for child in inlines {
                    child.append_plain_text(out);
                }
            }
            Self::Image { alt, url } => {
                if alt.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(alt);
                }
            }
        }
    }

    /// The plain words this inline draws, without Markdown marks.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.append_plain_text(&mut out);
        out
    }
}

/// Semantic kind of a GitHub-style Markdown callout (`> [!NOTE]`, `> [!WARNING]`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutKind {
    /// Informational note (`[!NOTE]`).
    Note,
    /// Helpful suggestion (`[!TIP]`).
    Tip,
    /// Key requirement or takeaway (`[!IMPORTANT]`).
    Important,
    /// Caution or potential pitfall (`[!WARNING]`).
    Warning,
    /// Dangerous or irreversible action (`[!CAUTION]`).
    Caution,
}

impl CalloutKind {
    /// Parses a GitHub-style callout tag (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`,
    /// `[!WARNING]`, `[!CAUTION]`) at the start of a quote line, returning the
    /// kind and any remaining text on that line.
    fn parse_tag(line: &str) -> Option<(Self, &str)> {
        let trimmed = line.trim_start();
        let after_open = trimmed.strip_prefix("[!")?;
        let close = after_open.find(']')?;
        let tag = &after_open[..close];
        let rest = &after_open[close + 1..];
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        let kind = match tag.to_ascii_uppercase().as_str() {
            "NOTE" => Self::Note,
            "TIP" => Self::Tip,
            "IMPORTANT" => Self::Important,
            "WARNING" => Self::Warning,
            "CAUTION" => Self::Caution,
            _ => return None,
        };
        Some((kind, rest.trim()))
    }
}

/// One block of a Markdown document, in reading order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdBlock {
    /// `# Heading` (levels 1 to 6) or a setext heading underlined with `===`/`---`.
    Heading {
        /// 1 for `#`, up to 6.
        level: u8,
        /// The heading's words.
        inlines: Vec<MdInline>,
    },
    /// Consecutive lines of text; line breaks inside are kept as `\n`.
    Paragraph(Vec<MdInline>),
    /// One item of a bullet (`-`, `*`, `+`), numbered (`1.`, `1)`), or task (`- [ ]`/`- [x]`) list.
    ListItem {
        /// Whether the item is numbered.
        ordered: bool,
        /// The number written before a numbered item.
        number: Option<u64>,
        /// Nesting depth, 0 for an item at the left edge.
        depth: usize,
        /// Task checkbox state when this item is a GFM task list item.
        task: Option<bool>,
        /// Zero-based source line index in the original Markdown text when `task.is_some()`.
        task_line: Option<usize>,
        /// The item's words.
        inlines: Vec<MdInline>,
    },
    /// Consecutive `>` lines.
    Quote(Vec<MdInline>),
    /// A GitHub-style callout block (`> [!WARNING]\n> ...`).
    Callout {
        /// Semantic kind of callout.
        kind: CalloutKind,
        /// The callout's body text.
        inlines: Vec<MdInline>,
    },
    /// A GFM pipe table.
    Table {
        /// Source for copying just this table, including alignment, escapes and inline
        /// formatting. Shared so a UI action can hold a snapshot without cloning cells.
        source: std::sync::Arc<str>,
        /// Parsed header cells, one per column.
        headers: Vec<Vec<MdInline>>,
        /// Column alignments matching `headers.len()`.
        alignments: Vec<TableAlign>,
        /// Parsed body rows, each padded/normalized to `headers.len()` cells.
        rows: Vec<Vec<Vec<MdInline>>>,
    },
    /// `---`, `***` or `___`.
    Rule,
    /// A standalone safe Markdown image (`![alt](url)`), never auto-fetched.
    Image {
        /// Alternative description text (may be empty).
        alt: String,
        /// Validated safe image URL or relative path.
        url: String,
    },
    /// A fenced code block, with the same index [`crate::extract_code_blocks`] gives it.
    Code(NoteCodeBlock),
}

impl MdBlock {
    /// The block's words without any Markdown marks: what a one-line preview or a
    /// search reads.
    #[must_use]
    pub fn plain_text(&self) -> String {
        match self {
            Self::Heading { inlines, .. }
            | Self::Paragraph(inlines)
            | Self::ListItem { inlines, .. }
            | Self::Quote(inlines)
            | Self::Callout { inlines, .. } => inline_plain_text(inlines),
            Self::Table { headers, rows, .. } => {
                let mut lines = Vec::with_capacity(1 + rows.len());
                lines.push(
                    headers
                        .iter()
                        .map(|cell| inline_plain_text(cell))
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
                for row in rows {
                    lines.push(
                        row.iter()
                            .map(|cell| inline_plain_text(cell))
                            .collect::<Vec<_>>()
                            .join(" | "),
                    );
                }
                lines.join("\n")
            }
            Self::Rule => String::new(),
            Self::Image { alt, url } => {
                if alt.is_empty() {
                    url.clone()
                } else {
                    alt.clone()
                }
            }
            Self::Code(block) => block.code.clone(),
        }
    }
}

/// The words of a run of inlines, without marks.
#[must_use]
pub fn inline_plain_text(inlines: &[MdInline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        inline.append_plain_text(&mut out);
    }
    out
}

/// A paragraph, quote, list item, or table being collected line by line.
enum Open {
    Paragraph(Vec<String>),
    Quote(Vec<String>),
    Item {
        ordered: bool,
        number: Option<u64>,
        depth: usize,
        task: Option<bool>,
        task_line: Option<usize>,
        lines: Vec<String>,
    },
    Table {
        source: String,
        headers: Vec<Vec<MdInline>>,
        alignments: Vec<TableAlign>,
        rows: Vec<Vec<Vec<MdInline>>>,
    },
}

/// The fence being read, and the lines inside it so far.
struct OpenFence {
    fence_char: char,
    fence_len: usize,
    language: Option<String>,
    lines: Vec<String>,
}

/// Reads a Markdown document into blocks (see the module documentation).
#[must_use]
pub fn parse_markdown(markdown: &str) -> Vec<MdBlock> {
    let mut parser = Parser::default();
    for (line_index, raw_line) in markdown.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        parser.line(line, line_index);
    }
    parser.finish()
}

#[derive(Default)]
struct Parser {
    blocks: Vec<MdBlock>,
    open: Option<Open>,
    fence: Option<OpenFence>,
    /// How far each open list level is indented, outermost first.
    list_indents: Vec<usize>,
    code_count: usize,
}

impl Parser {
    fn line(&mut self, line: &str, line_index: usize) {
        if let Some(fence) = self.fence.as_mut() {
            if is_closing_fence(line, fence.fence_char, fence.fence_len) {
                self.close_fence();
            } else {
                fence.lines.push(line.to_owned());
            }
            return;
        }
        if let Some((fence_char, fence_len, language)) = parse_opening_fence(line) {
            self.flush();
            self.fence = Some(OpenFence {
                fence_char,
                fence_len,
                language,
                lines: Vec::new(),
            });
            return;
        }
        if line.trim().is_empty() {
            self.flush();
            return;
        }
        // Check for a GFM table delimiter row right after a paragraph line.
        if let Some(Open::Paragraph(lines)) = self.open.as_ref()
            && let Some(header_line) = lines.last()
            && let Some((headers, alignments)) = parse_table_header_and_delimiter(header_line, line)
        {
            let source = format!("{header_line}\n{line}");
            if let Some(Open::Paragraph(mut prev_lines)) = self.open.take() {
                prev_lines.pop();
                if !prev_lines.is_empty() {
                    self.blocks
                        .push(MdBlock::Paragraph(parse_inlines(&prev_lines.join("\n"))));
                }
            }
            self.list_indents.clear();
            self.open = Some(Open::Table {
                source,
                headers,
                alignments,
                rows: Vec::new(),
            });
            return;
        }
        if let Some(level) = setext_level(line)
            && let Some(Open::Paragraph(lines)) = self.open.as_ref()
        {
            let text = lines.join("\n");
            self.open = None;
            self.list_indents.clear();
            self.blocks.push(MdBlock::Heading {
                level,
                inlines: parse_inlines(&text),
            });
            return;
        }
        if let Some((level, text)) = atx_heading(line) {
            self.flush();
            self.list_indents.clear();
            self.blocks.push(MdBlock::Heading {
                level,
                inlines: parse_inlines(text),
            });
            return;
        }
        if is_rule(line) {
            self.flush();
            self.list_indents.clear();
            self.blocks.push(MdBlock::Rule);
            return;
        }
        if let Some(content) = quote_content(line) {
            if let Some(Open::Quote(lines)) = self.open.as_mut() {
                lines.push(content.to_owned());
            } else {
                self.flush();
                self.list_indents.clear();
                self.open = Some(Open::Quote(vec![content.to_owned()]));
            }
            return;
        }
        if let Some(item) = list_marker(line) {
            self.flush();
            let depth = self.list_depth(item.indent);
            let lines = if item.content.is_empty() {
                Vec::new()
            } else {
                vec![item.content.to_owned()]
            };
            self.open = Some(Open::Item {
                ordered: item.ordered,
                number: item.number,
                depth,
                task: item.task,
                task_line: item.task.map(|_| line_index),
                lines,
            });
            return;
        }
        if let Some(Open::Table {
            source,
            headers,
            rows,
            ..
        }) = self.open.as_mut()
        {
            if line.contains('|') {
                source.push('\n');
                source.push_str(line);
                let col_count = headers.len();
                rows.push(parse_table_row(line, col_count));
                return;
            }
            self.flush();
        }
        match self.open.as_mut() {
            // A line right under a list item or a quote continues it, as CommonMark's
            // lazy continuation does.
            Some(Open::Item { lines, .. }) => lines.push(line.trim().to_owned()),
            Some(Open::Quote(lines)) => lines.push(line.trim().to_owned()),
            Some(Open::Paragraph(lines)) => lines.push(line.trim_end().to_owned()),
            Some(Open::Table { .. }) => unreachable!("table handled above"),
            None => {
                self.list_indents.clear();
                self.open = Some(Open::Paragraph(vec![line.trim_end().to_owned()]));
            }
        }
    }

    /// The depth of a list item indented by `indent` columns.
    fn list_depth(&mut self, indent: usize) -> usize {
        while self.list_indents.last().is_some_and(|&last| indent < last) {
            self.list_indents.pop();
        }
        match self.list_indents.last() {
            Some(&last) if last == indent => {}
            _ => self.list_indents.push(indent),
        }
        self.list_indents.len() - 1
    }

    fn flush(&mut self) {
        let Some(open) = self.open.take() else {
            return;
        };
        self.blocks.push(match open {
            Open::Paragraph(lines) => {
                let mut inlines = parse_inlines(&lines.join("\n"));
                if inlines.len() == 1
                    && matches!(inlines.first(), Some(MdInline::Image { .. }))
                    && let Some(MdInline::Image { alt, url }) = inlines.pop()
                {
                    MdBlock::Image { alt, url }
                } else {
                    MdBlock::Paragraph(inlines)
                }
            }
            Open::Quote(lines) => {
                if let Some(first) = lines.first()
                    && let Some((kind, inline_rest)) = CalloutKind::parse_tag(first)
                {
                    let mut body_lines = Vec::new();
                    if !inline_rest.is_empty() {
                        body_lines.push(inline_rest.to_owned());
                    }
                    body_lines.extend(lines.iter().skip(1).cloned());
                    if !body_lines.is_empty() {
                        MdBlock::Callout {
                            kind,
                            inlines: parse_inlines(&body_lines.join("\n")),
                        }
                    } else {
                        MdBlock::Quote(parse_inlines(&lines.join("\n")))
                    }
                } else {
                    MdBlock::Quote(parse_inlines(&lines.join("\n")))
                }
            }
            Open::Item {
                ordered,
                number,
                depth,
                task,
                task_line,
                lines,
            } => MdBlock::ListItem {
                ordered,
                number,
                depth,
                task,
                task_line,
                inlines: parse_inlines(&lines.join("\n")),
            },
            Open::Table {
                source,
                headers,
                alignments,
                rows,
            } => MdBlock::Table {
                source: source.into(),
                headers,
                alignments,
                rows,
            },
        });
    }

    fn close_fence(&mut self) {
        let Some(fence) = self.fence.take() else {
            return;
        };
        let code = fence.lines.join("\n");
        // Same rule as `extract_code_blocks`: a blank block offers nothing to run and
        // takes no index.
        if !code.trim().is_empty() {
            let index = self.code_count;
            self.code_count += 1;
            self.blocks.push(MdBlock::Code(NoteCodeBlock {
                language: fence.language,
                code,
                index,
            }));
        }
    }

    fn finish(mut self) -> Vec<MdBlock> {
        // An unclosed fence runs to the end of the document (a reply still streaming).
        self.close_fence();
        self.flush();
        self.blocks
    }
}

/// Checks whether `header_line` and `delimiter_line` form a GFM table header + separator.
fn parse_table_header_and_delimiter(
    header_line: &str,
    delimiter_line: &str,
) -> Option<(Vec<Vec<MdInline>>, Vec<TableAlign>)> {
    // At least one of the two rows must contain a pipe so plain setext `Title\n---`
    // is never mistaken for a 1-column table.
    if !header_line.contains('|') && !delimiter_line.contains('|') {
        return None;
    }
    let delim_cells = split_table_cells(delimiter_line);
    if delim_cells.is_empty() {
        return None;
    }
    let mut alignments = Vec::with_capacity(delim_cells.len());
    for cell in &delim_cells {
        alignments.push(parse_table_alignment(cell)?);
    }
    let header_cells = split_table_cells(header_line);
    if header_cells.len() != alignments.len() {
        return None;
    }
    let headers = header_cells
        .into_iter()
        .map(|cell| parse_inlines(&cell))
        .collect();
    Some((headers, alignments))
}

fn parse_table_alignment(cell: &str) -> Option<TableAlign> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return None;
    }
    let left_colon = trimmed.starts_with(':');
    let right_colon = trimmed.ends_with(':');
    let start = usize::from(left_colon);
    let end = trimmed.len().saturating_sub(usize::from(right_colon));
    if start >= end {
        return None;
    }
    let core = &trimmed[start..end];
    if !core.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (left_colon, right_colon) {
        (true, true) => TableAlign::Center,
        (false, true) => TableAlign::Right,
        _ => TableAlign::Left,
    })
}

fn parse_table_row(line: &str, col_count: usize) -> Vec<Vec<MdInline>> {
    let mut raw_cells = split_table_cells(line);
    if raw_cells.len() > col_count && col_count > 0 {
        let extra = raw_cells.split_off(col_count);
        if let Some(last) = raw_cells.last_mut() {
            for cell in extra {
                if !last.is_empty() {
                    last.push_str(" | ");
                }
                last.push_str(&cell);
            }
        }
    }
    let mut cells: Vec<Vec<MdInline>> = raw_cells
        .into_iter()
        .map(|cell| parse_inlines(&cell))
        .collect();
    while cells.len() < col_count {
        cells.push(Vec::new());
    }
    cells
}

fn strip_trailing_unescaped_pipe(s: &str) -> &str {
    let Some(before) = s.strip_suffix('|') else {
        return s;
    };
    let backslashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
    if backslashes.is_multiple_of(2) {
        before
    } else {
        s
    }
}

fn has_matching_backticks(rest: &str, run: usize) -> bool {
    let mut search = 0;
    while search < rest.len() {
        let Some(offset) = rest[search..].find('`') else {
            return false;
        };
        let at = search + offset;
        let closing = rest[at..].chars().take_while(|&c| c == '`').count();
        if closing == run {
            return true;
        }
        search = at + closing;
    }
    false
}

/// Splits one GFM table row into trimmed cell strings, respecting backtick code
/// spans and `\|` escapes.
fn split_table_cells(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let s = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let s = strip_trailing_unescaped_pipe(s);
    let bytes = s.as_bytes();
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut i = 0;
    let mut in_code: Option<usize> = None;

    while i < s.len() {
        let rest = &s[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '`' {
            let run = rest.chars().take_while(|&c| c == '`').count();
            match in_code {
                None => {
                    if has_matching_backticks(&s[i + run..], run) {
                        in_code = Some(run);
                    }
                }
                Some(open_run) if open_run == run => {
                    in_code = None;
                }
                Some(_) => {}
            }
            current.push_str(&rest[..run]);
            i += run;
            continue;
        }
        if in_code.is_none() && ch == '\\' && i + 1 < bytes.len() && bytes[i + 1] == b'|' {
            current.push('|');
            i += 2;
            continue;
        }
        if in_code.is_none() && ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
            i += 1;
            continue;
        }
        current.push(ch);
        i += ch.len_utf8();
    }
    cells.push(current.trim().to_owned());
    cells
}

/// `===` (level 1) or `---` (level 2) under a paragraph.
fn setext_level(line: &str) -> Option<u8> {
    let rest = strip_up_to_three_spaces(line).trim_end();
    if rest.is_empty() {
        return None;
    }
    if rest.chars().all(|ch| ch == '=') {
        Some(1)
    } else if rest.chars().all(|ch| ch == '-') {
        Some(2)
    } else {
        None
    }
}

/// `# Heading`: its level and words, without an optional closing `#` run.
fn atx_heading(line: &str) -> Option<(u8, &str)> {
    let rest = strip_up_to_three_spaces(line);
    let hashes = rest.chars().take_while(|&ch| ch == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = after.trim();
    // A closing run of `#` is decoration when a space separates it from the words.
    let without_closing = text.trim_end_matches('#');
    if without_closing.is_empty() {
        text = "";
    } else if without_closing.len() != text.len() && without_closing.ends_with([' ', '\t']) {
        text = without_closing.trim_end();
    }
    Some((u8::try_from(hashes).unwrap_or(6), text))
}

/// `---`, `***` or `___`, with optional spaces between the marks.
fn is_rule(line: &str) -> bool {
    let rest = strip_up_to_three_spaces(line).trim_end();
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 0;
    for ch in rest.chars() {
        if ch == first {
            count += 1;
        } else if ch != ' ' && ch != '\t' {
            return false;
        }
    }
    count >= 3
}

/// The words of a `>` line.
fn quote_content(line: &str) -> Option<&str> {
    let rest = strip_up_to_three_spaces(line);
    let after = rest.strip_prefix('>')?;
    Some(after.strip_prefix(' ').unwrap_or(after))
}

struct ListMarker<'a> {
    indent: usize,
    ordered: bool,
    number: Option<u64>,
    task: Option<bool>,
    content: &'a str,
}

/// A list item's marker: `-`, `*`, `+`, `1.` or `1)` followed by a space, plus
/// an optional GFM task checkbox (`[ ]`, `[x]`, `[X]`).
fn list_marker(line: &str) -> Option<ListMarker<'_>> {
    let mut indent = 0;
    let mut start = 0;
    for (offset, ch) in line.char_indices() {
        match ch {
            ' ' => indent += 1,
            '\t' => indent += 4,
            _ => {
                start = offset;
                break;
            }
        }
    }
    let rest = &line[start..];
    let first = rest.chars().next()?;
    let (ordered, number, after) = if matches!(first, '-' | '*' | '+') {
        (false, None, &rest[1..])
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let delimiter = rest[digits..].chars().next()?;
        if delimiter != '.' && delimiter != ')' {
            return None;
        }
        let number = rest[..digits].parse::<u64>().ok();
        (true, number, &rest[digits + 1..])
    };
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    if let Some((box_char_offset, checked)) = find_task_checkbox_byte_offset(line) {
        let after_bracket = &line[box_char_offset + 2..];
        return Some(ListMarker {
            indent,
            ordered,
            number,
            task: Some(checked),
            content: after_bracket.trim(),
        });
    }
    let content = after.trim();
    if content.is_empty() {
        return None;
    }
    Some(ListMarker {
        indent,
        ordered,
        number,
        task: None,
        content,
    })
}

/// Reads the inline marks of one block's text.
///
/// Recognised: `` `code` `` (any backtick run length), `**strong**`/`__strong__`,
/// `*emphasis*`/`_emphasis_`, `~~strikethrough~~`, nested inline combinations, and
/// `[text](url)`. An underscore inside a word is never a mark, so `snake_case_names`
/// stay as written. A backslash keeps the character after it from being read as a
/// mark, and both stay in the text.
#[must_use]
pub fn parse_inlines(text: &str) -> Vec<MdInline> {
    parse_inlines_inner(text, 0, false)
}

fn parse_inlines_inner(text: &str, depth: usize, in_link: bool) -> Vec<MdInline> {
    if text.is_empty() {
        return Vec::new();
    }
    if depth >= MAX_INLINE_DEPTH {
        return vec![MdInline::Text(text.to_owned())];
    }

    let mut out: Vec<MdInline> = Vec::new();
    let mut buf = String::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        match ch {
            '\\' => {
                buf.push('\\');
                i += 1;
                if let Some(next) = text[i..].chars().next()
                    && next.is_ascii_punctuation()
                {
                    buf.push(next);
                    i += next.len_utf8();
                }
            }
            '`' => {
                let run = rest.chars().take_while(|&c| c == '`').count();
                if let Some((code, end)) = code_span(text, i, run) {
                    push_inline(&mut out, &mut buf, MdInline::Code(code));
                    i = end;
                } else {
                    buf.push_str(&rest[..run]);
                    i += run;
                }
            }
            '*' | '_' => {
                let run = rest.chars().take_while(|&c| c == ch).count();
                if let Some((inline, end)) = delimited(text, i, ch, run, depth, in_link) {
                    push_inline(&mut out, &mut buf, inline);
                    i = end;
                } else {
                    buf.push_str(&rest[..run]);
                    i += run;
                }
            }
            '~' => {
                let run = rest.chars().take_while(|&c| c == '~').count();
                if run == 2
                    && let Some((inline, end)) = delimited_strike(text, i, depth, in_link)
                {
                    push_inline(&mut out, &mut buf, inline);
                    i = end;
                } else {
                    buf.push_str(&rest[..run]);
                    i += run;
                }
            }
            '!' if rest.starts_with("![") => {
                if let Some((parsed, end)) = parse_image(text, i) {
                    match parsed {
                        Some(image) => push_inline(&mut out, &mut buf, image),
                        None => buf.push_str(&text[i..end]),
                    }
                    i = end;
                } else {
                    buf.push('!');
                    i += 1;
                }
            }
            '[' if !in_link => {
                if let Some((link, end)) = link(text, i, depth) {
                    push_inline(&mut out, &mut buf, link);
                    i = end;
                } else {
                    buf.push('[');
                    i += 1;
                }
            }
            'h' if !in_link
                && (rest.starts_with("https://") || rest.starts_with("http://"))
                && bare_url_boundary_before(text, i) =>
            {
                if let Some((url, end)) = bare_url(text, i) {
                    push_inline(
                        &mut out,
                        &mut buf,
                        MdInline::Link {
                            inlines: vec![MdInline::Text(url.clone())],
                            url,
                        },
                    );
                    i = end;
                } else {
                    buf.push(ch);
                    i += ch.len_utf8();
                }
            }
            _ => {
                buf.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !buf.is_empty() {
        out.push(MdInline::Text(buf));
    }
    out
}

fn push_inline(out: &mut Vec<MdInline>, buf: &mut String, inline: MdInline) {
    if !buf.is_empty() {
        out.push(MdInline::Text(std::mem::take(buf)));
    }
    out.push(inline);
}

/// A code span opened by `run` backticks at `start`: its text and the byte after it.
fn code_span(text: &str, start: usize, run: usize) -> Option<(String, usize)> {
    let body_start = start + run;
    let mut search = body_start;
    while search < text.len() {
        let offset = text[search..].find('`')?;
        let at = search + offset;
        let closing = text[at..].chars().take_while(|&c| c == '`').count();
        if closing == run {
            let raw = &text[body_start..at];
            if raw.is_empty() {
                return None;
            }
            let code = if raw.len() >= 2
                && raw.starts_with(' ')
                && raw.ends_with(' ')
                && !raw.trim().is_empty()
            {
                raw[1..raw.len() - 1].to_owned()
            } else {
                raw.to_owned()
            };
            return Some((code, at + closing));
        }
        search = at + closing;
    }
    None
}

/// Scans `text[inner_start..]` for a closing run of `mark` with exact length `width`,
/// skipping backslash-escaped punctuation and inline code spans.
fn find_closing_delimiter(
    text: &str,
    inner_start: usize,
    mark: char,
    width: usize,
) -> Option<usize> {
    let mut i = inner_start;
    while i < text.len() {
        let rest = &text[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '\\' {
            i += 1;
            if let Some(next) = text[i..].chars().next()
                && next.is_ascii_punctuation()
            {
                i += next.len_utf8();
            }
            continue;
        }
        if ch == '`' {
            let run = rest.chars().take_while(|&c| c == '`').count();
            if let Some((_, end)) = code_span(text, i, run) {
                i = end;
            } else {
                i += run;
            }
            continue;
        }
        if ch == mark {
            let closing = rest.chars().take_while(|&c| c == mark).count();
            let inner = &text[inner_start..i];
            let last_inner = inner.chars().next_back();
            let after = text[i + closing..].chars().next();
            let fits = closing == width
                && !inner.is_empty()
                && last_inner.is_some_and(|c| !c.is_whitespace())
                && (mark != '_' || underscore_may_close(after));
            if fits {
                return Some(i);
            }
            i += closing;
            continue;
        }
        i += ch.len_utf8();
    }
    None
}

/// `**strong**`, `*emphasis*`, or `***strong emphasis***` (and the underscore forms)
/// opened at `start`.
fn delimited(
    text: &str,
    start: usize,
    mark: char,
    run: usize,
    depth: usize,
    in_link: bool,
) -> Option<(MdInline, usize)> {
    let before = text[..start].chars().next_back();
    // An underscore inside a word is part of the word.
    if mark == '_' && before.is_some_and(char::is_alphanumeric) {
        return None;
    }
    match run {
        1 => delimited_with_width(text, start, mark, 1, depth, in_link),
        2 => delimited_with_width(text, start, mark, 2, depth, in_link),
        3 => {
            if let Some((inner_end, end)) = match_delimited_span(text, start, mark, 3) {
                let inner = &text[start + 3..inner_end];
                let children = parse_inlines_inner(inner, depth + 1, in_link);
                return Some((MdInline::Strong(vec![MdInline::Emphasis(children)]), end));
            }
            delimited_with_width(text, start, mark, 2, depth, in_link)
                .or_else(|| delimited_with_width(text, start, mark, 1, depth, in_link))
        }
        _ => None,
    }
}

fn match_delimited_span(
    text: &str,
    start: usize,
    mark: char,
    width: usize,
) -> Option<(usize, usize)> {
    let inner_start = start + width;
    let first_inner = text[inner_start..].chars().next()?;
    if first_inner.is_whitespace() {
        return None;
    }
    let at = find_closing_delimiter(text, inner_start, mark, width)?;
    Some((at, at + width))
}

fn delimited_with_width(
    text: &str,
    start: usize,
    mark: char,
    width: usize,
    depth: usize,
    in_link: bool,
) -> Option<(MdInline, usize)> {
    let (at, end) = match_delimited_span(text, start, mark, width)?;
    let inner = &text[start + width..at];
    let children = parse_inlines_inner(inner, depth + 1, in_link);
    let inline = if width == 2 {
        MdInline::Strong(children)
    } else {
        MdInline::Emphasis(children)
    };
    Some((inline, end))
}

/// `~~strikethrough~~` opened at `start`.
fn delimited_strike(
    text: &str,
    start: usize,
    depth: usize,
    in_link: bool,
) -> Option<(MdInline, usize)> {
    let (at, end) = match_delimited_span(text, start, '~', 2)?;
    let inner = &text[start + 2..at];
    let children = parse_inlines_inner(inner, depth + 1, in_link);
    Some((MdInline::Strike(children), end))
}

/// Whether an underscore run followed by `after` may close: only before the end, a
/// space or closing punctuation, so `__init__.py` and `a_b` stay file and word names.
fn underscore_may_close(after: Option<char>) -> bool {
    after.is_none_or(|c| c.is_whitespace() || ",;:!?)]'\"".contains(c))
}

/// Whether a Markdown image URL is safe to expose as an image node (never
/// auto-fetched; rejects executable/local-file/inline-data schemes such as
/// `javascript:`, `vbscript:`, `data:`, `file:`, and protocol-relative `//`).
#[must_use]
pub fn is_safe_image_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || trimmed.starts_with("//")
    {
        return false;
    }
    if let Some(colon) = trimmed.find(':') {
        let before_colon = &trimmed[..colon];
        let is_scheme = !before_colon.is_empty()
            && !before_colon.contains(['/', '?', '#'])
            && before_colon
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'));
        if is_scheme {
            let lower = trimmed.to_ascii_lowercase();
            let rest = if let Some(r) = lower.strip_prefix("https://") {
                r
            } else if let Some(r) = lower.strip_prefix("http://") {
                r
            } else {
                return false;
            };
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            return !host.is_empty() && !host.contains('@');
        }
    }
    true
}

/// `![alt](url)` opened at `start`. Returns `Some((Some(MdInline::Image { .. }), end))`
/// for safe image URLs, `Some((None, end))` when the syntax is valid but the URL is
/// unsafe (so the caller preserves the raw literal without falling through to `[alt](url)`),
/// and `None` when not an image construct.
fn parse_image(text: &str, start: usize) -> Option<(Option<MdInline>, usize)> {
    if !text[start..].starts_with("![") {
        return None;
    }
    let alt_start = start + 2;
    let mut i = alt_start;
    let mut alt_end = None;
    while i < text.len() {
        let rest = &text[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        match ch {
            '\\' => {
                i += 1;
                if let Some(next) = text[i..].chars().next()
                    && next.is_ascii_punctuation()
                {
                    i += next.len_utf8();
                }
            }
            '`' => {
                let run = rest.chars().take_while(|&c| c == '`').count();
                if let Some((_, end)) = code_span(text, i, run) {
                    i = end;
                } else {
                    i += run;
                }
            }
            '[' | '\n' => return None,
            ']' => {
                alt_end = Some(i);
                break;
            }
            _ => i += ch.len_utf8(),
        }
    }
    let alt_end = alt_end?;
    if !text[alt_end..].starts_with("](") {
        return None;
    }
    let url_start = alt_end + 2;
    let mut j = url_start;
    let mut paren_depth = 0usize;
    let mut url_end = None;
    while j < text.len() {
        let Some(ch) = text[j..].chars().next() else {
            break;
        };
        match ch {
            ' ' | '\t' | '\n' | '\r' => return None,
            '(' => {
                paren_depth += 1;
                j += 1;
            }
            ')' => {
                if paren_depth == 0 {
                    url_end = Some(j);
                    break;
                }
                paren_depth -= 1;
                j += 1;
            }
            _ => j += ch.len_utf8(),
        }
    }
    let url_end = url_end?;
    if url_end == url_start {
        return None;
    }
    let url = &text[url_start..url_end];
    if !is_safe_image_url(url) {
        return Some((None, url_end + 1));
    }
    Some((
        Some(MdInline::Image {
            alt: text[alt_start..alt_end].to_owned(),
            url: url.to_owned(),
        }),
        url_end + 1,
    ))
}

/// `[text](url)` opened at `start`, supporting nested inline formatting in the
/// label and balanced parentheses in the URL.
fn link(text: &str, start: usize, depth: usize) -> Option<(MdInline, usize)> {
    let label_start = start + 1;
    let mut i = label_start;
    let mut label_end = None;
    while i < text.len() {
        let rest = &text[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        match ch {
            '\\' => {
                i += 1;
                if let Some(next) = text[i..].chars().next()
                    && next.is_ascii_punctuation()
                {
                    i += next.len_utf8();
                }
            }
            '`' => {
                let run = rest.chars().take_while(|&c| c == '`').count();
                if let Some((_, end)) = code_span(text, i, run) {
                    i = end;
                } else {
                    i += run;
                }
            }
            '[' | '\n' => return None,
            ']' => {
                label_end = Some(i);
                break;
            }
            _ => i += ch.len_utf8(),
        }
    }
    let label_end = label_end?;
    if !text[label_end..].starts_with("](") {
        return None;
    }
    let label = &text[label_start..label_end];
    if label.trim().is_empty() {
        return None;
    }
    let url_start = label_end + 2;
    let mut j = url_start;
    let mut paren_depth = 0usize;
    let mut url_end = None;
    while j < text.len() {
        let Some(ch) = text[j..].chars().next() else {
            break;
        };
        match ch {
            ' ' | '\t' | '\n' | '\r' => return None,
            '(' => {
                paren_depth += 1;
                j += 1;
            }
            ')' => {
                if paren_depth == 0 {
                    url_end = Some(j);
                    break;
                }
                paren_depth -= 1;
                j += 1;
            }
            _ => j += ch.len_utf8(),
        }
    }
    let url_end = url_end?;
    if url_end == url_start {
        return None;
    }
    Some((
        MdInline::Link {
            inlines: parse_inlines_inner(label, depth + 1, true),
            url: text[url_start..url_end].to_owned(),
        },
        url_end + 1,
    ))
}

/// Bare autolinks only begin at the start of text or after non-alphanumeric delimiters.
fn bare_url_boundary_before(text: &str, start: usize) -> bool {
    text[..start]
        .chars()
        .next_back()
        .is_none_or(|prev| !prev.is_alphanumeric() && prev != '_' && prev != '-')
}

/// Parses a bare `http://...` or `https://...` autolink starting at `start`.
fn bare_url(text: &str, start: usize) -> Option<(String, usize)> {
    let rest = &text[start..];
    let scheme_len = if rest.starts_with("https://") {
        "https://".len()
    } else if rest.starts_with("http://") {
        "http://".len()
    } else {
        return None;
    };
    let mut end = start + scheme_len;
    while end < text.len() {
        let Some(ch) = text[end..].chars().next() else {
            break;
        };
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
            break;
        }
        end += ch.len_utf8();
    }
    // Trim trailing sentence punctuation and unmatched closing brackets/parens.
    while end > start + scheme_len {
        let Some(last) = text[start..end].chars().next_back() else {
            break;
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            end -= last.len_utf8();
            continue;
        }
        if last == ')' {
            let slice = &text[start..end];
            let opens = slice.bytes().filter(|&b| b == b'(').count();
            let closes = slice.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        if last == ']' {
            let slice = &text[start..end];
            let opens = slice.bytes().filter(|&b| b == b'[').count();
            let closes = slice.bytes().filter(|&b| b == b']').count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        break;
    }
    let host_part = &text[start + scheme_len..end];
    if host_part.is_empty()
        || !host_part
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '[')
    {
        return None;
    }
    Some((text[start..end].to_owned(), end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract_code_blocks;
    use crate::note::toggle_markdown_task_line;

    fn text(value: &str) -> MdInline {
        MdInline::Text(value.to_owned())
    }

    fn collect_inline_kept(inlines: &[MdInline], kept: &mut String) {
        for inline in inlines {
            match inline {
                MdInline::Text(s) | MdInline::Code(s) => kept.push_str(s),
                MdInline::Strong(children)
                | MdInline::Emphasis(children)
                | MdInline::Strike(children) => collect_inline_kept(children, kept),
                MdInline::Link { inlines, url } => {
                    collect_inline_kept(inlines, kept);
                    kept.push_str(url);
                }
                MdInline::Image { alt, url } => {
                    kept.push_str(alt);
                    kept.push_str(url);
                }
            }
        }
    }

    /// Every alphanumeric character a document keeps, wherever it is kept, sorted: what
    /// must equal the source's alphanumeric characters for nothing visible to be lost.
    fn kept_characters(blocks: &[MdBlock]) -> Vec<char> {
        let mut kept = String::new();
        for block in blocks {
            match block {
                MdBlock::Heading { inlines, .. }
                | MdBlock::Paragraph(inlines)
                | MdBlock::Quote(inlines)
                | MdBlock::Callout { inlines, .. } => collect_inline_kept(inlines, &mut kept),
                MdBlock::ListItem {
                    number,
                    task,
                    inlines,
                    ..
                } => {
                    if let Some(number) = number {
                        kept.push_str(&number.to_string());
                    }
                    if *task == Some(true) {
                        kept.push('x');
                    }
                    collect_inline_kept(inlines, &mut kept);
                }
                MdBlock::Table { headers, rows, .. } => {
                    for cell in headers {
                        collect_inline_kept(cell, &mut kept);
                    }
                    for row in rows {
                        for cell in row {
                            collect_inline_kept(cell, &mut kept);
                        }
                    }
                }
                MdBlock::Rule => {}
                MdBlock::Image { alt, url } => {
                    kept.push_str(alt);
                    kept.push_str(url);
                }
                MdBlock::Code(block) => {
                    if let Some(language) = &block.language {
                        kept.push_str(language);
                    }
                    kept.push_str(&block.code);
                }
            }
        }
        alphanumerics(&kept)
    }

    fn alphanumerics(text: &str) -> Vec<char> {
        let mut chars: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).collect();
        chars.sort_unstable();
        chars
    }

    #[test]
    fn headings_of_every_level_and_closing_hashes() {
        let blocks = parse_markdown("# One\n### Three ###\n####### seven\n#hashtag");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Heading {
                    level: 1,
                    inlines: vec![text("One")]
                },
                MdBlock::Heading {
                    level: 3,
                    inlines: vec![text("Three")]
                },
                MdBlock::Paragraph(vec![text("####### seven\n#hashtag")]),
            ]
        );
    }

    #[test]
    fn a_setext_underline_turns_the_paragraph_into_a_heading() {
        let blocks = parse_markdown("Title\n=====\nSub\n---\n\n---");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Heading {
                    level: 1,
                    inlines: vec![text("Title")]
                },
                MdBlock::Heading {
                    level: 2,
                    inlines: vec![text("Sub")]
                },
                MdBlock::Rule,
            ]
        );
    }

    #[test]
    fn bullet_and_numbered_lists_keep_their_depth_and_numbers() {
        let blocks =
            parse_markdown("- one\n  - nested\n    continued\n- two\n\n3. third\n4) fourth");
        assert_eq!(
            blocks,
            vec![
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 0,
                    task: None,
                    task_line: None,
                    inlines: vec![text("one")]
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 1,
                    task: None,
                    task_line: None,
                    inlines: vec![text("nested\ncontinued")]
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 0,
                    task: None,
                    task_line: None,
                    inlines: vec![text("two")]
                },
                MdBlock::ListItem {
                    ordered: true,
                    number: Some(3),
                    depth: 0,
                    task: None,
                    task_line: None,
                    inlines: vec![text("third")]
                },
                MdBlock::ListItem {
                    ordered: true,
                    number: Some(4),
                    depth: 0,
                    task: None,
                    task_line: None,
                    inlines: vec![text("fourth")]
                },
            ]
        );
    }

    #[test]
    fn task_list_items_capture_state_and_exact_source_line_indices() {
        let source = "# Runbook\n\n- [ ] Check disk\n  - [x] Verify **nginx**\n1. [X] Reload service\n- regular item";
        let blocks = parse_markdown(source);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Heading {
                    level: 1,
                    inlines: vec![text("Runbook")],
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 0,
                    task: Some(false),
                    task_line: Some(2),
                    inlines: vec![text("Check disk")],
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 1,
                    task: Some(true),
                    task_line: Some(3),
                    inlines: vec![text("Verify "), MdInline::Strong(vec![text("nginx")])],
                },
                MdBlock::ListItem {
                    ordered: true,
                    number: Some(1),
                    depth: 0,
                    task: Some(true),
                    task_line: Some(4),
                    inlines: vec![text("Reload service")],
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 0,
                    task: None,
                    task_line: None,
                    inlines: vec![text("regular item")],
                },
            ]
        );

        // Round-trip with toggle_markdown_task_line using the parsed task_line index.
        let MdBlock::ListItem {
            task: Some(false),
            task_line: Some(line_idx),
            ..
        } = &blocks[1]
        else {
            panic!("expected unchecked task at block 1");
        };
        let toggled = toggle_markdown_task_line(source, *line_idx).expect("toggled");
        let reparsed = parse_markdown(&toggled);
        assert!(matches!(
            &reparsed[1],
            MdBlock::ListItem {
                task: Some(true),
                task_line: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn gfm_tables_parse_alignments_escaped_pipes_inline_code_and_ragged_rows() {
        let source = "\
Intro line
| Service | Command | Port |
| :--- | :---: | ---: |
| **nginx** | `nginx -t | head` | 443 |
| app \\| api | ~~old~~ | 8080 | extra |
| db | `pg_isready` |

After table";
        let blocks = parse_markdown(source);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph(vec![text("Intro line")]),
                MdBlock::Table {
                    source: source
                        .lines()
                        .skip(1)
                        .take(5)
                        .collect::<Vec<_>>()
                        .join("\n")
                        .into(),
                    headers: vec![
                        vec![text("Service")],
                        vec![text("Command")],
                        vec![text("Port")]
                    ],
                    alignments: vec![TableAlign::Left, TableAlign::Center, TableAlign::Right],
                    rows: vec![
                        vec![
                            vec![MdInline::Strong(vec![text("nginx")])],
                            vec![MdInline::Code("nginx -t | head".to_owned())],
                            vec![text("443")],
                        ],
                        vec![
                            vec![text("app | api")],
                            vec![MdInline::Strike(vec![text("old")])],
                            vec![text("8080 | extra")],
                        ],
                        vec![
                            vec![text("db")],
                            vec![MdInline::Code("pg_isready".to_owned())],
                            vec![],
                        ],
                    ],
                },
                MdBlock::Paragraph(vec![text("After table")]),
            ]
        );
        assert_eq!(kept_characters(&blocks), alphanumerics(source));
    }

    #[test]
    fn quotes_and_rules() {
        let blocks = parse_markdown("> careful\n> twice\n\n***\n- - -");
        assert_eq!(
            blocks,
            vec![
                MdBlock::Quote(vec![text("careful\ntwice")]),
                MdBlock::Rule,
                MdBlock::Rule,
            ]
        );
    }

    #[test]
    fn inline_code_strong_emphasis_strike_nested_and_links() {
        let inlines = parse_inlines(
            "Run `df -h` then **check *disk* and `df`** ~~old~~ via [**docs**](https://en.wikipedia.org/wiki/Rust_(lang)) or ``a`b``.",
        );
        assert_eq!(
            inlines,
            vec![
                text("Run "),
                MdInline::Code("df -h".to_owned()),
                text(" then "),
                MdInline::Strong(vec![
                    text("check "),
                    MdInline::Emphasis(vec![text("disk")]),
                    text(" and "),
                    MdInline::Code("df".to_owned()),
                ]),
                text(" "),
                MdInline::Strike(vec![text("old")]),
                text(" via "),
                MdInline::Link {
                    inlines: vec![MdInline::Strong(vec![text("docs")])],
                    url: "https://en.wikipedia.org/wiki/Rust_(lang)".to_owned(),
                },
                text(" or "),
                MdInline::Code("a`b".to_owned()),
                text("."),
            ]
        );
        assert_eq!(
            inline_plain_text(&inlines),
            "Run df -h then check disk and df old via docs or a`b."
        );

        // Triple asterisks and nested strikethrough.
        assert_eq!(
            parse_inlines("***both*** and ~~**bold strike**~~"),
            vec![
                MdInline::Strong(vec![MdInline::Emphasis(vec![text("both")])]),
                text(" and "),
                MdInline::Strike(vec![MdInline::Strong(vec![text("bold strike")])]),
            ]
        );
        // Single tilde stays literal (common for ~/path and ~50ms).
        assert_eq!(parse_inlines("~/logs ~50ms"), vec![text("~/logs ~50ms")]);
    }

    #[test]
    fn unrecognised_marks_stay_as_written() {
        for source in [
            "rm *.log and *.tmp",
            "my_snake_case_name and __init__.py",
            "a ** b ** c",
            "unclosed `tick and **bold and ~~strike",
            "[not a link] and [also](not a link)",
            "escaped \\*star\\* stays",
            "2 * 3 = 6",
            "___",
        ] {
            let blocks = parse_markdown(source);
            let plain: String = blocks.iter().map(MdBlock::plain_text).collect();
            if source == "___" {
                assert_eq!(blocks, vec![MdBlock::Rule]);
                continue;
            }
            assert_eq!(plain, source, "{source}");
        }
        assert_eq!(
            parse_inlines("my_snake_case_name"),
            vec![text("my_snake_case_name")]
        );
    }

    #[test]
    fn code_blocks_take_the_same_indices_as_extract_code_blocks() {
        let source = "# Steps\n\n| K | V |\n| - | - |\n| a | b |\n\n```sh\ndf -h\n```\n\n- [ ] Check\n\n~~~\n\n~~~\n- item\n````bash\necho `a`\n```\nstill code\n````\n> quote\n```python\nprint(1)";
        let blocks = parse_markdown(source);
        let from_blocks: Vec<NoteCodeBlock> = blocks
            .iter()
            .filter_map(|block| match block {
                MdBlock::Code(code) => Some(code.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(from_blocks, extract_code_blocks(source));
        assert_eq!(
            from_blocks.iter().map(|b| b.index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(from_blocks[1].code, "echo `a`\n```\nstill code");
    }

    #[test]
    fn an_unclosed_fence_is_code_to_the_end_as_while_streaming() {
        let source = "Here is the command:\n\n```sh\nsystemctl status nginx\njournalctl -u ng";
        let blocks = parse_markdown(source);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Paragraph(vec![text("Here is the command:")]),
                MdBlock::Code(NoteCodeBlock {
                    language: Some("sh".to_owned()),
                    code: "systemctl status nginx\njournalctl -u ng".to_owned(),
                    index: 0,
                }),
            ]
        );
        assert_eq!(
            blocks
                .iter()
                .filter_map(|b| match b {
                    MdBlock::Code(code) => Some(code.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            extract_code_blocks(source)
        );
        // A fence that has just opened has nothing to show yet.
        assert_eq!(
            parse_markdown("Text\n```sh\n"),
            vec![MdBlock::Paragraph(vec![text("Text")])]
        );
    }

    #[test]
    fn no_visible_character_is_lost() {
        for source in [
            "# Restart nginx\n\nFirst **check** the `config`:\n\n```sh\nnginx -t\n```\n\n1. Reload with *care*\n2. See [the docs](https://nginx.org/docs)\n\n> Note: keep a_b_c\n\n---\nDone.",
            "Mixed ** unmatched * marks _ and ` ticks ~~tilde [brackets] (parens) # not heading",
            "* item one\n* item two\n  continued line\n10. ten\n\n```\nunclosed fence body",
            "Title\n===\ntext\r\nwith crlf\r\n",
            "中文 **粗体 *斜体*** 与 `代码` 和 ~~删除线~~ 和 [链接](https://例子.cn)",
            "\\_escaped\\_ and \\`tick\\`",
            "| A | B |\n| :--- | ---: |\n| 1 | **2** |\n| 3 | 4 | 5 |\n\n- [ ] todo\n- [x] done",
        ] {
            let blocks = parse_markdown(source);
            assert_eq!(kept_characters(&blocks), alphanumerics(source), "{source}");
        }
    }

    #[test]
    fn crlf_line_endings_are_read_like_lf() {
        assert_eq!(
            parse_markdown(
                "# Head\r\n\r\n- [ ] item\r\n\r\n| A | B |\r\n| - | - |\r\n| 1 | 2 |\r\n"
            ),
            parse_markdown("# Head\n\n- [ ] item\n\n| A | B |\n| - | - |\n| 1 | 2 |\n")
        );
    }

    #[test]
    fn github_callouts_parse_and_preserve_body() {
        let blocks = parse_markdown("> [!WARNING]\n> Restarting drops **active** sessions.");
        assert_eq!(
            blocks,
            vec![MdBlock::Callout {
                kind: CalloutKind::Warning,
                inlines: vec![
                    text("Restarting drops "),
                    MdInline::Strong(vec![text("active")]),
                    text(" sessions."),
                ],
            }]
        );

        let inline_tip = parse_markdown("> [!tip] Check logs first");
        assert_eq!(
            inline_tip,
            vec![MdBlock::Callout {
                kind: CalloutKind::Tip,
                inlines: vec![text("Check logs first")],
            }]
        );

        // Bare tag without body stays a normal quote so nothing is lost.
        let bare = parse_markdown("> [!NOTE]");
        assert_eq!(bare, vec![MdBlock::Quote(vec![text("[!NOTE]")])]);
    }

    #[test]
    fn bare_http_and_https_urls_become_autolinks() {
        let inlines = parse_inlines(
            "See https://example.com/docs_(v2). Also (http://127.0.0.1:8080/health) and `https://literal.test`.",
        );
        assert_eq!(
            inlines,
            vec![
                text("See "),
                MdInline::Link {
                    inlines: vec![text("https://example.com/docs_(v2)")],
                    url: "https://example.com/docs_(v2)".to_owned(),
                },
                text(". Also ("),
                MdInline::Link {
                    inlines: vec![text("http://127.0.0.1:8080/health")],
                    url: "http://127.0.0.1:8080/health".to_owned(),
                },
                text(") and "),
                MdInline::Code("https://literal.test".to_owned()),
                text("."),
            ]
        );
    }

    #[test]
    fn safe_images_parse_as_block_or_inline_while_unsafe_schemes_stay_literal_text() {
        let source = "\
![Topology Diagram](https://example.com/topology.png)

Status ![ok](./assets/ok.svg) and ![](http://127.0.0.1:8080/chart.png)

Unsafe ![xss](javascript:alert(1)) and ![svg](data:image/svg+xml,<svg/>) and ![local](file:///etc/passwd)";
        let blocks = parse_markdown(source);
        assert_eq!(
            blocks,
            vec![
                MdBlock::Image {
                    alt: "Topology Diagram".to_owned(),
                    url: "https://example.com/topology.png".to_owned(),
                },
                MdBlock::Paragraph(vec![
                    text("Status "),
                    MdInline::Image {
                        alt: "ok".to_owned(),
                        url: "./assets/ok.svg".to_owned(),
                    },
                    text(" and "),
                    MdInline::Image {
                        alt: String::new(),
                        url: "http://127.0.0.1:8080/chart.png".to_owned(),
                    },
                ]),
                MdBlock::Paragraph(vec![text(
                    "Unsafe ![xss](javascript:alert(1)) and ![svg](data:image/svg+xml,<svg/>) and ![local](file:///etc/passwd)"
                )]),
            ]
        );
        assert_eq!(blocks[0].plain_text(), "Topology Diagram");
        assert_eq!(kept_characters(&blocks), alphanumerics(source));

        assert!(is_safe_image_url("https://example.com/a.png"));
        assert!(is_safe_image_url("http://127.0.0.1:8080/a.png"));
        assert!(is_safe_image_url("./img/a.png"));
        assert!(!is_safe_image_url("javascript:alert(1)"));
        assert!(!is_safe_image_url("data:image/png;base64,AAAA"));
        assert!(!is_safe_image_url("file:///etc/passwd"));
        assert!(!is_safe_image_url("//evil.example/a.png"));
        assert!(!is_safe_image_url("https://user:pass@example.com/a.png"));
    }
}
