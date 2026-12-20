//! Pure-Rust line-level diff calculator for file-write change previews (R7).
//!
//! Uses a linear-space Myers shortest-edit-script algorithm with a hard line
//! limit so large files degrade gracefully to a truncated summary without
//! allocating quadratic tables or introducing external diff dependencies.

use serde::{Deserialize, Serialize};

/// Default maximum line count on either side before falling back to a truncated
/// summary instead of computing line-by-line hunks.
pub const DEFAULT_DIFF_MAX_LINES: usize = 4_000;

/// Default number of unchanged context lines kept above and below each change
/// inside a hunk.
pub const DEFAULT_DIFF_CONTEXT_LINES: usize = 3;

/// Configuration for [`compute_line_diff_with_options`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffOptions {
    /// Number of unchanged context lines included around changes.
    pub context_lines: usize,
    /// Maximum number of lines allowed on either side before truncating.
    pub max_lines: usize,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            context_lines: DEFAULT_DIFF_CONTEXT_LINES,
            max_lines: DEFAULT_DIFF_MAX_LINES,
        }
    }
}

/// High-level classification of a [`TextDiff`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextDiffKind {
    /// Both texts have identical lines.
    Unchanged,
    /// The original text had no lines and the new text adds content.
    NewFile,
    /// The text was modified with line additions, removals, or both.
    Modified,
    /// At least one side exceeded the configured line limit, so detailed hunks
    /// were omitted.
    Truncated,
}

/// Kind of one line inside a [`DiffHunk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// Unchanged surrounding line.
    Context,
    /// Line present only in the new text.
    Added,
    /// Line present only in the old text.
    Removed,
}

/// One line inside a [`DiffHunk`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Whether the line is context, added, or removed.
    pub kind: DiffLineKind,
    /// 1-based line number in the original text (`None` for added lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<usize>,
    /// 1-based line number in the new text (`None` for removed lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<usize>,
    /// Line text without trailing line endings.
    pub text: String,
}

/// A contiguous group of changed lines with surrounding context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// 1-based starting line in the original text (`0` when empty).
    pub old_start: usize,
    /// Number of original lines covered by this hunk.
    pub old_count: usize,
    /// 1-based starting line in the new text (`0` when empty).
    pub new_start: usize,
    /// Number of new lines covered by this hunk.
    pub new_count: usize,
    /// Ordered lines in this hunk.
    pub lines: Vec<DiffLine>,
}

impl DiffHunk {
    /// Formats a standard unified-diff hunk header (`@@ -a,b +c,d @@`).
    #[must_use]
    pub fn header(&self) -> String {
        format!(
            "@@ -{},{} +{},{} @@",
            self.old_start, self.old_count, self.new_start, self.new_count
        )
    }
}

/// Structured line-level diff between an original and proposed text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDiff {
    /// Hunks describing changed regions with surrounding context.
    pub hunks: Vec<DiffHunk>,
    /// Number of added lines (approximate upper bound when `truncated` is true).
    pub added: usize,
    /// Number of removed lines (approximate upper bound when `truncated` is true).
    pub removed: usize,
    /// Total number of lines in the original text.
    pub old_lines: usize,
    /// Total number of lines in the new text.
    pub new_lines: usize,
    /// Whether detailed diff computation was skipped due to the line limit.
    pub truncated: bool,
}

impl TextDiff {
    /// Classifies this diff as unchanged, new file, modified, or truncated.
    #[must_use]
    pub fn kind(&self) -> TextDiffKind {
        if self.truncated {
            TextDiffKind::Truncated
        } else if self.added == 0 && self.removed == 0 {
            TextDiffKind::Unchanged
        } else if self.old_lines == 0 && self.new_lines > 0 {
            TextDiffKind::NewFile
        } else {
            TextDiffKind::Modified
        }
    }

    /// Whether there are no differences and no truncation.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kind() == TextDiffKind::Unchanged
    }

    /// Whether the diff represents changes or a truncated large-file comparison.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.is_empty()
    }
}

/// Returns `true` when `bytes` looks like binary data (contains a NUL byte or is
/// not valid UTF-8).
#[must_use]
pub fn looks_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Computes a line-level diff using [`DiffOptions::default`].
#[must_use]
pub fn compute_line_diff(old: &str, new: &str) -> TextDiff {
    compute_line_diff_with_options(old, new, DiffOptions::default())
}

/// Computes a line-level diff for a newly created file against an empty baseline.
#[must_use]
pub fn compute_new_file_diff(content: &str, options: DiffOptions) -> TextDiff {
    compute_line_diff_with_options("", content, options)
}

/// Computes a line-level diff with custom context and line-limit options.
#[must_use]
pub fn compute_line_diff_with_options(old: &str, new: &str, options: DiffOptions) -> TextDiff {
    let old_lines: Vec<&str> = split_lines(old);
    let new_lines: Vec<&str> = split_lines(new);
    let old_total = old_lines.len();
    let new_total = new_lines.len();

    let (prefix, suffix) = common_affixes(&old_lines, &new_lines);
    let old_mid = &old_lines[prefix..old_total - suffix];
    let new_mid = &new_lines[prefix..new_total - suffix];

    if old_total > options.max_lines || new_total > options.max_lines {
        return TextDiff {
            hunks: Vec::new(),
            added: new_mid.len(),
            removed: old_mid.len(),
            old_lines: old_total,
            new_lines: new_total,
            truncated: true,
        };
    }

    if old_mid.is_empty() && new_mid.is_empty() {
        return TextDiff {
            hunks: Vec::new(),
            added: 0,
            removed: 0,
            old_lines: old_total,
            new_lines: new_total,
            truncated: false,
        };
    }

    let mut ops = Vec::with_capacity(old_total.max(new_total));
    for idx in 0..prefix {
        ops.push(EditOp::Equal {
            old_idx: idx,
            new_idx: idx,
        });
    }
    diff_range(old_mid, new_mid, prefix, prefix, &mut ops);
    for step in 0..suffix {
        ops.push(EditOp::Equal {
            old_idx: old_total - suffix + step,
            new_idx: new_total - suffix + step,
        });
    }

    let mut added = 0usize;
    let mut removed = 0usize;
    for op in &ops {
        match op {
            EditOp::Equal { .. } => {}
            EditOp::Delete { .. } => removed += 1,
            EditOp::Insert { .. } => added += 1,
        }
    }

    let hunks = build_hunks(&ops, &old_lines, &new_lines, options.context_lines);
    TextDiff {
        hunks,
        added,
        removed,
        old_lines: old_total,
        new_lines: new_total,
        truncated: false,
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}

fn common_affixes(a: &[&str], b: &[&str]) -> (usize, usize) {
    let min_len = a.len().min(b.len());
    let mut prefix = 0;
    while prefix < min_len && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < min_len - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    (prefix, suffix)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditOp {
    Equal { old_idx: usize, new_idx: usize },
    Delete { old_idx: usize },
    Insert { new_idx: usize },
}

#[derive(Clone, Copy, Debug)]
struct MiddleEdit {
    /// Start of the edit + snake segment in `a`/`b`.
    left_a: usize,
    left_b: usize,
    /// End of the edit + snake segment in `a`/`b`.
    right_a: usize,
    right_b: usize,
    /// Whether the single edit precedes the snake (`true`) or follows it (`false`).
    edit_first: bool,
    /// Whether the single edit is a deletion from `a` (`true`) or insertion from `b` (`false`).
    is_delete: bool,
    /// Length of the diagonal snake.
    snake_len: usize,
}

fn diff_range(a: &[&str], b: &[&str], old_base: usize, new_base: usize, ops: &mut Vec<EditOp>) {
    let (prefix, suffix) = common_affixes(a, b);
    for step in 0..prefix {
        ops.push(EditOp::Equal {
            old_idx: old_base + step,
            new_idx: new_base + step,
        });
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];
    let a_base = old_base + prefix;
    let b_base = new_base + prefix;

    if a_mid.is_empty() {
        for idx in 0..b_mid.len() {
            ops.push(EditOp::Insert {
                new_idx: b_base + idx,
            });
        }
    } else if b_mid.is_empty() {
        for idx in 0..a_mid.len() {
            ops.push(EditOp::Delete {
                old_idx: a_base + idx,
            });
        }
    } else {
        let mid = find_middle_edit(a_mid, b_mid);
        diff_range(
            &a_mid[..mid.left_a],
            &b_mid[..mid.left_b],
            a_base,
            b_base,
            ops,
        );
        if mid.edit_first {
            let (snake_a, snake_b) = if mid.is_delete {
                ops.push(EditOp::Delete {
                    old_idx: a_base + mid.left_a,
                });
                (mid.left_a + 1, mid.left_b)
            } else {
                ops.push(EditOp::Insert {
                    new_idx: b_base + mid.left_b,
                });
                (mid.left_a, mid.left_b + 1)
            };
            for step in 0..mid.snake_len {
                ops.push(EditOp::Equal {
                    old_idx: a_base + snake_a + step,
                    new_idx: b_base + snake_b + step,
                });
            }
        } else {
            for step in 0..mid.snake_len {
                ops.push(EditOp::Equal {
                    old_idx: a_base + mid.left_a + step,
                    new_idx: b_base + mid.left_b + step,
                });
            }
            if mid.is_delete {
                ops.push(EditOp::Delete {
                    old_idx: a_base + mid.left_a + mid.snake_len,
                });
            } else {
                ops.push(EditOp::Insert {
                    new_idx: b_base + mid.left_b + mid.snake_len,
                });
            }
        }
        diff_range(
            &a_mid[mid.right_a..],
            &b_mid[mid.right_b..],
            a_base + mid.right_a,
            b_base + mid.right_b,
            ops,
        );
    }

    let suffix_old_start = old_base + a.len() - suffix;
    let suffix_new_start = new_base + b.len() - suffix;
    for step in 0..suffix {
        ops.push(EditOp::Equal {
            old_idx: suffix_old_start + step,
            new_idx: suffix_new_start + step,
        });
    }
}

/// Linear-space Myers middle-snake finder on two non-empty slices whose first
/// and last elements differ.
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
fn find_middle_edit(a: &[&str], b: &[&str]) -> MiddleEdit {
    let n = a.len();
    let m = b.len();
    let max_d = (n + m).div_ceil(2);
    let delta = n as isize - m as isize;
    let odd = (delta & 1) != 0;

    let offset = (max_d + 1) as isize;
    let size = 2 * max_d + 3;
    let mut vf = vec![-1_isize; size];
    let mut vb = vec![-1_isize; size];

    // Both `a[0] != b[0]` and `a[n - 1] != b[m - 1]` hold because common
    // affixes were stripped before entering here.
    vf[offset as usize] = 0;
    vb[offset as usize] = 0;

    for d in 1..=max_d {
        let d_i = d as isize;

        // Forward pass for edit distance `d`.
        let mut k = -d_i;
        while k <= d_i {
            let down_x = if k < d_i {
                vf[(k + 1 + offset) as usize]
            } else {
                -1
            };
            let down_valid = down_x >= 0 && down_x - k <= m as isize;

            let right_prev = if k > -d_i {
                vf[(k - 1 + offset) as usize]
            } else {
                -1
            };
            let right_x = if right_prev >= 0 { right_prev + 1 } else { -1 };
            let right_valid = right_x >= 0 && right_x <= n as isize && right_x - k <= m as isize;

            if !down_valid && !right_valid {
                vf[(k + offset) as usize] = -1;
                k += 2;
                continue;
            }

            let (is_delete, left_a, left_b, x0, y0) =
                if right_valid && (!down_valid || right_x > down_x) {
                    let x0 = right_x as usize;
                    let y0 = (right_x - k) as usize;
                    (true, x0 - 1, y0, x0, y0)
                } else {
                    let x0 = down_x as usize;
                    let y0 = (down_x - k) as usize;
                    (false, x0, y0 - 1, x0, y0)
                };

            let mut x = x0;
            let mut y = y0;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            vf[(k + offset) as usize] = x as isize;

            if odd {
                let rk = delta - k;
                let prev_d = d_i - 1;
                if rk >= -prev_d && rk <= prev_d {
                    let rx = vb[(rk + offset) as usize];
                    if rx >= 0 && x as isize + rx >= n as isize {
                        return MiddleEdit {
                            left_a,
                            left_b,
                            right_a: x,
                            right_b: y,
                            edit_first: true,
                            is_delete,
                            snake_len: x - x0,
                        };
                    }
                }
            }

            k += 2;
        }

        // Backward pass for edit distance `d`.
        let mut rk = -d_i;
        while rk <= d_i {
            let down_rx = if rk < d_i {
                vb[(rk + 1 + offset) as usize]
            } else {
                -1
            };
            let down_valid = down_rx >= 0 && down_rx - rk <= m as isize;

            let right_prev = if rk > -d_i {
                vb[(rk - 1 + offset) as usize]
            } else {
                -1
            };
            let right_rx = if right_prev >= 0 { right_prev + 1 } else { -1 };
            let right_valid =
                right_rx >= 0 && right_rx <= n as isize && right_rx - rk <= m as isize;

            if !down_valid && !right_valid {
                vb[(rk + offset) as usize] = -1;
                rk += 2;
                continue;
            }

            let (is_delete, right_a, right_b, rx0, ry0) =
                if right_valid && (!down_valid || right_rx > down_rx) {
                    let rx0 = right_rx as usize;
                    let ry0 = (right_rx - rk) as usize;
                    (true, n - (rx0 - 1), m - ry0, rx0, ry0)
                } else {
                    let rx0 = down_rx as usize;
                    let ry0 = (down_rx - rk) as usize;
                    (false, n - rx0, m - (ry0 - 1), rx0, ry0)
                };

            let mut rx = rx0;
            let mut ry = ry0;
            while rx < n && ry < m && a[n - 1 - rx] == b[m - 1 - ry] {
                rx += 1;
                ry += 1;
            }
            vb[(rk + offset) as usize] = rx as isize;

            if !odd {
                let fk = delta - rk;
                if fk >= -d_i && fk <= d_i {
                    let fx = vf[(fk + offset) as usize];
                    if fx >= 0 && fx + rx as isize >= n as isize {
                        return MiddleEdit {
                            left_a: n - rx,
                            left_b: m - ry,
                            right_a,
                            right_b,
                            edit_first: false,
                            is_delete,
                            snake_len: rx - rx0,
                        };
                    }
                }
            }

            rk += 2;
        }
    }

    // Reachable only if `max_d` were miscalculated; fall back cleanly to
    // deleting the first element of `a`.
    MiddleEdit {
        left_a: 0,
        left_b: 0,
        right_a: 1,
        right_b: 0,
        edit_first: true,
        is_delete: true,
        snake_len: 0,
    }
}

fn build_hunks(
    ops: &[EditOp],
    old_lines: &[&str],
    new_lines: &[&str],
    context_lines: usize,
) -> Vec<DiffHunk> {
    let mut change_ranges: Vec<(usize, usize)> = Vec::new();
    let mut idx = 0;
    while idx < ops.len() {
        if matches!(ops[idx], EditOp::Equal { .. }) {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < ops.len() && !matches!(ops[idx], EditOp::Equal { .. }) {
            idx += 1;
        }
        let end = idx;
        let ctx_start = start.saturating_sub(context_lines);
        let ctx_end = (end + context_lines).min(ops.len());
        if let Some(last) = change_ranges.last_mut()
            && ctx_start <= last.1
        {
            last.1 = ctx_end;
        } else {
            change_ranges.push((ctx_start, ctx_end));
        }
    }

    let mut hunks = Vec::with_capacity(change_ranges.len());
    for (start, end) in change_ranges {
        let mut lines = Vec::with_capacity(end - start);
        let mut first_old: Option<usize> = None;
        let mut first_new: Option<usize> = None;
        let mut old_count = 0usize;
        let mut new_count = 0usize;

        for op in &ops[start..end] {
            match *op {
                EditOp::Equal { old_idx, new_idx } => {
                    let old_line = old_idx + 1;
                    let new_line = new_idx + 1;
                    first_old.get_or_insert(old_line);
                    first_new.get_or_insert(new_line);
                    old_count += 1;
                    new_count += 1;
                    lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        old_line: Some(old_line),
                        new_line: Some(new_line),
                        text: old_lines[old_idx].to_owned(),
                    });
                }
                EditOp::Delete { old_idx } => {
                    let old_line = old_idx + 1;
                    first_old.get_or_insert(old_line);
                    old_count += 1;
                    lines.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        old_line: Some(old_line),
                        new_line: None,
                        text: old_lines[old_idx].to_owned(),
                    });
                }
                EditOp::Insert { new_idx } => {
                    let new_line = new_idx + 1;
                    first_new.get_or_insert(new_line);
                    new_count += 1;
                    lines.push(DiffLine {
                        kind: DiffLineKind::Added,
                        old_line: None,
                        new_line: Some(new_line),
                        text: new_lines[new_idx].to_owned(),
                    });
                }
            }
        }

        // For pure insertions/deletions with zero context, compute the anchor
        // line number from preceding ops so headers stay meaningful.
        let old_start = first_old.unwrap_or_else(|| {
            if old_count == 0 {
                ops[..start]
                    .iter()
                    .filter(|op| matches!(op, EditOp::Equal { .. } | EditOp::Delete { .. }))
                    .count()
            } else {
                1
            }
        });
        let new_start = first_new.unwrap_or_else(|| {
            if new_count == 0 {
                ops[..start]
                    .iter()
                    .filter(|op| matches!(op, EditOp::Equal { .. } | EditOp::Insert { .. }))
                    .count()
            } else {
                1
            }
        });

        hunks.push(DiffHunk {
            old_start,
            old_count,
            new_start,
            new_count,
            lines,
        });
    }

    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_ops(old: &str, new: &str) -> Vec<String> {
        let old_lines = split_lines(old);
        let new_lines = split_lines(new);
        let mut ops = Vec::new();
        diff_range(&old_lines, &new_lines, 0, 0, &mut ops);
        let mut rebuilt = Vec::new();
        for op in ops {
            match op {
                EditOp::Equal { old_idx, .. } => rebuilt.push(old_lines[old_idx].to_owned()),
                EditOp::Delete { .. } => {}
                EditOp::Insert { new_idx } => rebuilt.push(new_lines[new_idx].to_owned()),
            }
        }
        rebuilt
    }

    #[test]
    fn identical_and_empty_files_produce_unchanged_diff() {
        let empty = compute_line_diff("", "");
        assert_eq!(empty.kind(), TextDiffKind::Unchanged);
        assert!(empty.is_empty());
        assert!(!empty.has_changes());
        assert_eq!(empty.added, 0);
        assert_eq!(empty.removed, 0);
        assert!(empty.hunks.is_empty());

        let same = compute_line_diff("alpha\nbeta\ngamma\n", "alpha\nbeta\ngamma\n");
        assert_eq!(same.kind(), TextDiffKind::Unchanged);
        assert!(same.is_empty());
        assert_eq!(same.old_lines, 3);
        assert_eq!(same.new_lines, 3);
    }

    #[test]
    fn new_file_and_full_deletion_classify_correctly() {
        let created = compute_new_file_diff("line 1\nline 2\n", DiffOptions::default());
        assert_eq!(created.kind(), TextDiffKind::NewFile);
        assert_eq!(created.old_lines, 0);
        assert_eq!(created.new_lines, 2);
        assert_eq!(created.added, 2);
        assert_eq!(created.removed, 0);
        assert_eq!(created.hunks.len(), 1);
        assert_eq!(created.hunks[0].header(), "@@ -0,0 +1,2 @@");
        assert!(
            created.hunks[0]
                .lines
                .iter()
                .all(|line| line.kind == DiffLineKind::Added)
        );

        let cleared = compute_line_diff("line 1\nline 2\n", "");
        assert_eq!(cleared.kind(), TextDiffKind::Modified);
        assert_eq!(cleared.old_lines, 2);
        assert_eq!(cleared.new_lines, 0);
        assert_eq!(cleared.added, 0);
        assert_eq!(cleared.removed, 2);
        assert_eq!(cleared.hunks.len(), 1);
        assert_eq!(cleared.hunks[0].header(), "@@ -1,2 +0,0 @@");
    }

    #[test]
    fn additions_deletions_and_modifications_group_into_hunks_with_context() {
        let old = (1..=20)
            .map(|i| format!("line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut new_vec: Vec<String> = (1..=20).map(|i| format!("line-{i}")).collect();
        new_vec[1] = "line-2-edited".to_owned();
        new_vec.remove(15); // removes line-16
        new_vec.insert(15, "inserted-a".to_owned());
        new_vec.insert(16, "inserted-b".to_owned());
        let new = new_vec.join("\n");

        let diff = compute_line_diff(&old, &new);
        assert_eq!(diff.kind(), TextDiffKind::Modified);
        assert!(!diff.truncated);
        assert_eq!(diff.removed, 2);
        assert_eq!(diff.added, 3);
        assert_eq!(diff.hunks.len(), 2);

        assert_eq!(diff.hunks[0].old_start, 1);
        assert_eq!(diff.hunks[0].new_start, 1);
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "line-2")
        );
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "line-2-edited")
        );

        assert!(
            diff.hunks[1]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text == "line-16")
        );
        assert!(
            diff.hunks[1]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "inserted-a")
        );
        assert!(
            diff.hunks[1]
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "inserted-b")
        );
    }

    #[test]
    fn large_file_exceeding_max_lines_falls_back_to_truncated_summary() {
        let old = (0..105)
            .map(|i| format!("old-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let new = (0..105)
            .map(|i| {
                if i == 50 {
                    "changed-50".to_owned()
                } else {
                    format!("old-{i}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let diff = compute_line_diff_with_options(
            &old,
            &new,
            DiffOptions {
                context_lines: 3,
                max_lines: 100,
            },
        );
        assert_eq!(diff.kind(), TextDiffKind::Truncated);
        assert!(diff.truncated);
        assert!(diff.has_changes());
        assert!(diff.hunks.is_empty());
        assert_eq!(diff.old_lines, 105);
        assert_eq!(diff.new_lines, 105);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);

        // Exactly at the default limit (4,000 lines) still succeeds without truncation.
        let at_limit_old = (0..DEFAULT_DIFF_MAX_LINES)
            .map(|i| format!("row-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let at_limit_new = at_limit_old.replacen("row-2000", "row-2000-new", 1);
        let full = compute_line_diff(&at_limit_old, &at_limit_new);
        assert_eq!(full.kind(), TextDiffKind::Modified);
        assert!(!full.truncated);
        assert_eq!(full.added, 1);
        assert_eq!(full.removed, 1);
        assert_eq!(full.hunks.len(), 1);
    }

    #[test]
    fn myers_script_reconstructs_new_across_tricky_cases() {
        let cases = [
            ("a", "b"),
            ("a\nb", "c"),
            ("c", "a\nb"),
            ("a\nb\nc\nd", "b\nd\ne\na"),
            ("x\ny\nx\ny\nx", "y\nx\nz\nx\ny"),
            ("1\n2\n3\n4\n5", "5\n4\n3\n2\n1"),
            ("dup\ndup\ndup", "dup\nmid\ndup\ndup\nend"),
            ("a\r\nb\r\nc", "a\nb2\nc"),
        ];
        for (old, new) in cases {
            let expected: Vec<String> = split_lines(new).into_iter().map(str::to_owned).collect();
            assert_eq!(apply_ops(old, new), expected, "old={old:?} new={new:?}");
        }
    }

    #[test]
    fn binary_detection_flags_nul_bytes_and_invalid_utf8() {
        assert!(!looks_binary(b"plain utf-8 text\n\xe4\xb8\xad\xe6\x96\x87"));
        assert!(looks_binary(b"png\x00header"));
        assert!(looks_binary(&[0xff, 0xfe, 0x00, 0x61]));
        assert!(looks_binary(&[0x80, 0x81]));
    }
}
