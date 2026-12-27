//! Search the same decoded stream as the log preview. Keep one result and
//! a bounded overlap instead of indexing every line of a potentially huge log.
use super::{PAGE_BYTES, PlainText, check_file};
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl Stamp {
    pub(super) fn of(meta: Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
        }
    }

    pub(super) fn at(path: &Path) -> Option<Self> {
        check_file(path).ok()?;
        std::fs::symlink_metadata(path).ok().map(Self::of)
    }
}

#[derive(Debug)]
pub(super) struct Hit {
    pub index: usize,
    pub total: usize,
    pub page: u64,
    pub text: String,
    pub highlight: std::ops::Range<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Unavailable,
    Interrupted,
}

pub(super) fn scan(
    path: &Path,
    expected: &Stamp,
    needle: &str,
    index: usize,
    cancel: &AtomicBool,
) -> Result<Option<Hit>, Failure> {
    if Stamp::at(path).as_ref() != Some(expected) {
        return Err(Failure::Unavailable);
    }
    let mut file = File::open(path).map_err(|_| Failure::Unavailable)?;
    if file.metadata().map(Stamp::of).as_ref().ok() != Some(expected) {
        return Err(Failure::Unavailable);
    }
    let found = search_stream(&mut file, expected.len, needle, index, cancel)?;
    if Stamp::at(path).as_ref() != Some(expected) {
        return Err(Failure::Unavailable);
    }
    Ok(found)
}

fn search_stream(
    input: &mut impl Read,
    mut remaining: u64,
    needle: &str,
    index: usize,
    cancel: &AtomicBool,
) -> Result<Option<Hit>, Failure> {
    const CONTEXT: usize = 240;
    let mut parser = PlainText::default();
    let mut block = [0; PAGE_BYTES as usize];
    let mut text = String::new();
    let mut start = 0;
    let mut page = 0;
    let mut total = 0;
    let mut result: Option<Hit> = None;
    while remaining > 0 && !needle.is_empty() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::Interrupted);
        }
        let size = remaining.min(PAGE_BYTES) as usize;
        input
            .read_exact(&mut block[..size])
            .map_err(|_| Failure::Interrupted)?;
        page += 1;
        remaining -= size as u64;
        let added = parser.feed(&block[..size]);
        if let Some(hit) = &mut result {
            let missing = (hit.highlight.end + CONTEXT).saturating_sub(hit.text.len());
            hit.text
                .push_str(&added[..added.ceil_char_boundary(missing)]);
        }
        text.push_str(&added);
        while let Some(delta) = text[start..].find(needle) {
            let at = start + delta;
            start = at + needle.len();
            if total == index {
                // Keep the match on the first line, including on a small screen.
                let prefix = text.ceil_char_boundary(at.saturating_sub(48));
                let left = text[prefix..at]
                    .rfind(['\n', '\t', '\u{2028}', '\u{2029}'])
                    .map_or(prefix, |sep| text.ceil_char_boundary(prefix + sep + 1));
                // Round up so that only a real end of input can leave room for
                // another chunk. Rounding down could splice in unrelated text.
                let right = text.ceil_char_boundary(start + CONTEXT);
                result = Some(Hit {
                    index,
                    total: 0,
                    page,
                    text: text[left..right].to_owned(),
                    highlight: at - left..start - left,
                });
            }
            total += 1;
        }
        // Search only starts that may still extend beyond this chunk.
        start = start.max(text.ceil_char_boundary(text.len().saturating_sub(needle.len() - 1)));
        let drop = text.floor_char_boundary(start.saturating_sub(CONTEXT));
        text.drain(..drop);
        start -= drop;
    }
    if let Some(hit) = &mut result {
        hit.total = total;
        if let Some(end) = hit.text[hit.highlight.end..].find(['\n', '\u{2028}', '\u{2029}']) {
            hit.text.truncate(hit.highlight.end + end);
        }
    }
    Ok(result)
}
