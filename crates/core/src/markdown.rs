//! A small, dependency-free Markdown reader for AI replies and runbook notes.
//!
//! The application draws assistant replies and note bodies from the blocks this
//! module returns. It understands the subset people actually write in those places -
//! headings, paragraphs, bullet and numbered lists, quotes, rules, fenced code and the
//! common inline marks (code, strong, emphasis, links) - and leaves everything else as
//! the text it was. Two promises hold for every input:
//!
//! * fenced code is found with exactly the rules of [`extract_code_blocks`], so a
//!   [`MdBlock::Code`] carries the same [`NoteCodeBlock::index`] the rest of the
//!   application already uses for "insert" and "run" (and an unclosed fence, as in a
//!   reply that is still streaming, runs to the end of the text);
//! * no visible character is dropped: syntax that is not recognised stays in the text,
//!   and only the delimiters of recognised syntax are taken away.
//!
//! [`extract_code_blocks`]: crate::extract_code_blocks

use crate::note::{NoteCodeBlock, is_closing_fence, parse_opening_fence, strip_up_to_three_spaces};

/// One run of inline text inside a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MdInline {
    /// Plain text, which may contain line breaks.
    Text(String),
    /// `` `code` ``: drawn in the code face.
    Code(String),
    /// `**strong**` or `__strong__`.
    Strong(String),
    /// `*emphasis*` or `_emphasis_`.
    Emphasis(String),
    /// `[text](url)`: only the text is drawn; the address is kept but never opened.
    Link {
        /// The words of the link.
        text: String,
        /// Where the link points.
        url: String,
    },
}

impl MdInline {
    /// The words this run draws.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Code(text) | Self::Strong(text) | Self::Emphasis(text) => text,
            Self::Link { text, .. } => text,
        }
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
    /// One item of a bullet (`-`, `*`, `+`) or numbered (`1.`, `1)`) list.
    ListItem {
        /// Whether the item is numbered.
        ordered: bool,
        /// The number written before a numbered item.
        number: Option<u64>,
        /// Nesting depth, 0 for an item at the left edge.
        depth: usize,
        /// The item's words.
        inlines: Vec<MdInline>,
    },
    /// Consecutive `>` lines.
    Quote(Vec<MdInline>),
    /// `---`, `***` or `___`.
    Rule,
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
            | Self::Quote(inlines) => inline_plain_text(inlines),
            Self::Rule => String::new(),
            Self::Code(block) => block.code.clone(),
        }
    }
}

/// The words of a run of inlines, without marks.
#[must_use]
pub fn inline_plain_text(inlines: &[MdInline]) -> String {
    inlines.iter().map(MdInline::text).collect()
}

/// A paragraph, quote or list item being collected line by line.
enum Open {
    Paragraph(Vec<String>),
    Quote(Vec<String>),
    Item {
        ordered: bool,
        number: Option<u64>,
        depth: usize,
        lines: Vec<String>,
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
    for raw_line in markdown.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        parser.line(line);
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
    fn line(&mut self, line: &str) {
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
            self.open = Some(Open::Item {
                ordered: item.ordered,
                number: item.number,
                depth,
                lines: vec![item.content.to_owned()],
            });
            return;
        }
        match self.open.as_mut() {
            // A line right under a list item or a quote continues it, as CommonMark's
            // lazy continuation does.
            Some(Open::Item { lines, .. }) => lines.push(line.trim().to_owned()),
            Some(Open::Quote(lines)) => lines.push(line.trim().to_owned()),
            Some(Open::Paragraph(lines)) => lines.push(line.trim_end().to_owned()),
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
            Open::Paragraph(lines) => MdBlock::Paragraph(parse_inlines(&lines.join("\n"))),
            Open::Quote(lines) => MdBlock::Quote(parse_inlines(&lines.join("\n"))),
            Open::Item {
                ordered,
                number,
                depth,
                lines,
            } => MdBlock::ListItem {
                ordered,
                number,
                depth,
                inlines: parse_inlines(&lines.join("\n")),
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
    content: &'a str,
}

/// A list item's marker: `-`, `*`, `+`, `1.` or `1)` followed by a space.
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
    let content = after.trim();
    if content.is_empty() {
        return None;
    }
    Some(ListMarker {
        indent,
        ordered,
        number,
        content,
    })
}

/// Reads the inline marks of one block's text.
///
/// Recognised: `` `code` `` (any backtick run length), `**strong**`/`__strong__`,
/// `*emphasis*`/`_emphasis_` and `[text](url)`. An underscore inside a word is never a
/// mark, so `snake_case_names` stay as written. A backslash keeps the character after
/// it from being read as a mark, and both stay in the text.
#[must_use]
pub fn parse_inlines(text: &str) -> Vec<MdInline> {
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
                if let Some((inline, end)) = delimited(text, i, ch, run) {
                    push_inline(&mut out, &mut buf, inline);
                    i = end;
                } else {
                    buf.push_str(&rest[..run]);
                    i += run;
                }
            }
            '[' => {
                if let Some((link, end)) = link(text, i) {
                    push_inline(&mut out, &mut buf, link);
                    i = end;
                } else {
                    buf.push('[');
                    i += 1;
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

/// `**strong**` or `*emphasis*` (or the underscore forms) opened at `start`.
fn delimited(text: &str, start: usize, mark: char, run: usize) -> Option<(MdInline, usize)> {
    let before = text[..start].chars().next_back();
    // An underscore inside a word is part of the word.
    if mark == '_' && before.is_some_and(char::is_alphanumeric) {
        return None;
    }
    let width = match run {
        1 => 1,
        2 => 2,
        _ => return None,
    };
    let inner_start = start + width;
    let first_inner = text[inner_start..].chars().next()?;
    if first_inner.is_whitespace() {
        return None;
    }
    let mut search = inner_start;
    while search < text.len() {
        let offset = text[search..].find(mark)?;
        let at = search + offset;
        let closing = text[at..].chars().take_while(|&c| c == mark).count();
        let inner = &text[inner_start..at];
        let last_inner = inner.chars().next_back();
        let after = text[at + closing..].chars().next();
        let fits = closing == width
            && !inner.is_empty()
            && last_inner.is_some_and(|c| !c.is_whitespace())
            && (mark != '_' || underscore_may_close(after));
        if fits {
            let inner = inner.to_owned();
            let inline = if width == 2 {
                MdInline::Strong(inner)
            } else {
                MdInline::Emphasis(inner)
            };
            return Some((inline, at + closing));
        }
        search = at + closing;
    }
    None
}

/// Whether an underscore run followed by `after` may close: only before the end, a
/// space or closing punctuation, so `__init__.py` and `a_b` stay file and word names.
fn underscore_may_close(after: Option<char>) -> bool {
    after.is_none_or(|c| c.is_whitespace() || ",;:!?)]'\"".contains(c))
}

/// `[text](url)` opened at `start`.
fn link(text: &str, start: usize) -> Option<(MdInline, usize)> {
    let label_start = start + 1;
    let label_len = text[label_start..].find([']', '[', '\n'])?;
    let label_end = label_start + label_len;
    if !text[label_end..].starts_with("](") {
        return None;
    }
    let label = &text[label_start..label_end];
    if label.trim().is_empty() {
        return None;
    }
    let url_start = label_end + 2;
    let url_len = text[url_start..].find([')', ' ', '\t', '\n'])?;
    let url_end = url_start + url_len;
    if !text[url_end..].starts_with(')') || url_len == 0 {
        return None;
    }
    Some((
        MdInline::Link {
            text: label.to_owned(),
            url: text[url_start..url_end].to_owned(),
        },
        url_end + 1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract_code_blocks;

    fn text(value: &str) -> MdInline {
        MdInline::Text(value.to_owned())
    }

    /// Every alphanumeric character a document keeps, wherever it is kept, sorted: what
    /// must equal the source's alphanumeric characters for nothing visible to be lost.
    fn kept_characters(blocks: &[MdBlock]) -> Vec<char> {
        let mut kept = String::new();
        let inline_text = |inlines: &[MdInline], kept: &mut String| {
            for inline in inlines {
                kept.push_str(inline.text());
                if let MdInline::Link { url, .. } = inline {
                    kept.push_str(url);
                }
            }
        };
        for block in blocks {
            match block {
                MdBlock::Heading { inlines, .. }
                | MdBlock::Paragraph(inlines)
                | MdBlock::Quote(inlines) => inline_text(inlines, &mut kept),
                MdBlock::ListItem {
                    number, inlines, ..
                } => {
                    if let Some(number) = number {
                        kept.push_str(&number.to_string());
                    }
                    inline_text(inlines, &mut kept);
                }
                MdBlock::Rule => {}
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
                    inlines: vec![text("one")]
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 1,
                    inlines: vec![text("nested\ncontinued")]
                },
                MdBlock::ListItem {
                    ordered: false,
                    number: None,
                    depth: 0,
                    inlines: vec![text("two")]
                },
                MdBlock::ListItem {
                    ordered: true,
                    number: Some(3),
                    depth: 0,
                    inlines: vec![text("third")]
                },
                MdBlock::ListItem {
                    ordered: true,
                    number: Some(4),
                    depth: 0,
                    inlines: vec![text("fourth")]
                },
            ]
        );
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
    fn inline_code_strong_emphasis_and_links() {
        let inlines = parse_inlines(
            "Run `df -h` then **check** the *disk* via [docs](https://example.com) or ``a`b``.",
        );
        assert_eq!(
            inlines,
            vec![
                text("Run "),
                MdInline::Code("df -h".to_owned()),
                text(" then "),
                MdInline::Strong("check".to_owned()),
                text(" the "),
                MdInline::Emphasis("disk".to_owned()),
                text(" via "),
                MdInline::Link {
                    text: "docs".to_owned(),
                    url: "https://example.com".to_owned()
                },
                text(" or "),
                MdInline::Code("a`b".to_owned()),
                text("."),
            ]
        );
        assert_eq!(
            inline_plain_text(&inlines),
            "Run df -h then check the disk via docs or a`b."
        );
    }

    #[test]
    fn unrecognised_marks_stay_as_written() {
        for source in [
            "rm *.log and *.tmp",
            "my_snake_case_name and __init__.py",
            "a ** b ** c",
            "unclosed `tick and **bold",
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
        let source = "# Steps\n\n```sh\ndf -h\n```\n\nText between.\n\n~~~\n\n~~~\n- item\n````bash\necho `a`\n```\nstill code\n````\n> quote\n```python\nprint(1)";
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
            "Mixed ** unmatched * marks _ and ` ticks [brackets] (parens) # not heading",
            "* item one\n* item two\n  continued line\n10. ten\n\n```\nunclosed fence body",
            "Title\n===\ntext\r\nwith crlf\r\n",
            "中文 **粗体** 与 `代码` 和 [链接](https://例子.cn)",
            "\\_escaped\\_ and \\`tick\\`",
        ] {
            let blocks = parse_markdown(source);
            assert_eq!(kept_characters(&blocks), alphanumerics(source), "{source}");
        }
    }

    #[test]
    fn crlf_line_endings_are_read_like_lf() {
        assert_eq!(
            parse_markdown("# Head\r\n\r\n- item\r\n"),
            parse_markdown("# Head\n\n- item\n")
        );
    }
}
