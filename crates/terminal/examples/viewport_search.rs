//! CPU-only viewport, scrollback and command-block workloads for comparing
//! terminal changes (R5).
//!
//! Run with `cargo run --release -p shellune-terminal --example viewport_search`.
//!
//! The workload is a full 10,000-line scrollback followed by 1,000 finished OSC 133
//! command blocks and one still running. Every search result count is compared
//! with a naive reference that reads the grid row by row through snapshots (for
//! the scrollback) or walks every block (for the block list); a mismatch exits
//! with a non-zero status. The timings are reported, not judged.
use shellune_terminal::core::{HistoryPosition, SearchOptions};
use shellune_terminal::{BlockFilter, CommandBlock, CommandBlockId, GridSize, TerminalCore};
use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const COLS: usize = 120;
const ROWS: usize = 40;
const SCROLLBACK: usize = 10_000;
const FINISHED_BLOCKS: usize = 1_000;
const OUTPUT_LINES: usize = 8;
const RUNS: usize = 5;

const HISTORY_QUERY: &str = "entry";
const BLOCK_QUERY: &str = "error";

fn osc(payload: &str) -> String {
    format!("\x1b]{payload}\x07")
}

fn feed_block(terminal: &mut TerminalCore, index: usize, end: Option<i32>) {
    let mut bytes = String::new();
    bytes.push_str(&osc("133;A"));
    bytes.push_str("$ ");
    bytes.push_str(&osc("133;B"));
    bytes.push_str(&format!("make target-{index}"));
    bytes.push_str(&osc("133;C"));
    bytes.push_str("\r\n");
    for line in 0..OUTPUT_LINES {
        let word = if end.is_some_and(|code| code != 0) && line == OUTPUT_LINES - 1 {
            "error"
        } else {
            "ok"
        };
        bytes.push_str(&format!(
            "entry {index} line {line} {word} {}\r\n",
            "x".repeat(40)
        ));
    }
    if let Some(code) = end {
        bytes.push_str(&osc(&format!("133;D;{code}")));
    }
    terminal.feed(bytes.as_bytes());
}

fn build() -> TerminalCore {
    let mut terminal = TerminalCore::new(COLS, ROWS, SCROLLBACK);
    let line = "entry ".repeat(18) + "\r\n";
    for _ in 0..10_040 {
        terminal.feed(line.as_bytes());
    }
    for index in 0..FINISHED_BLOCKS {
        let code = if index % 7 == 3 { 1 } else { 0 };
        feed_block(&mut terminal, index, Some(code));
    }
    feed_block(&mut terminal, FINISHED_BLOCKS, None);
    terminal
}

/// Every grid line from the top of the scrollback to the bottom of the screen,
/// read one viewport at a time. Restores the live bottom afterwards.
fn grid_lines(terminal: &mut TerminalCore) -> Vec<String> {
    let history = terminal.history();
    let mut lines = vec![None; history + ROWS];
    let mut offset = history;
    loop {
        let current = terminal.display_offset();
        terminal.scroll(offset as i32 - current as i32);
        assert_eq!(terminal.display_offset(), offset, "the viewport moved");
        let snapshot = terminal.snapshot();
        for (row, rendered) in snapshot.rows.iter().enumerate() {
            let text: String = rendered
                .cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect();
            lines[history - offset + row] = Some(text);
        }
        if offset == 0 {
            break;
        }
        offset = offset.saturating_sub(ROWS);
    }
    terminal.scroll_to_bottom();
    lines
        .into_iter()
        .map(|line| line.expect("every line was read"))
        .collect()
}

/// Literal, case-insensitive, non-overlapping occurrences, the default search.
fn naive_count(text: &str, query: &str) -> usize {
    text.to_lowercase().matches(&query.to_lowercase()).count()
}

fn naive_history_hits(lines: &[String], query: &str) -> usize {
    lines.iter().map(|line| naive_count(line, query)).sum()
}

fn naive_block_ids(blocks: &[CommandBlock], query: &str) -> Vec<CommandBlockId> {
    blocks
        .iter()
        .filter(|block| {
            query.is_empty()
                || naive_count(&block.command, query) > 0
                || naive_count(&block.output, query) > 0
        })
        .map(|block| block.id)
        .collect()
}

/// Block ids for `query`, through the terminal's id-only block search.
fn block_ids(terminal: &TerminalCore, query: &str) -> Vec<CommandBlockId> {
    terminal
        .search_block_ids(query, BlockFilter::All, SearchOptions::literal())
        .expect("a literal query compiles")
}

/// Runs `work` several times and reports the fastest and the median run.
fn timed<T>(mut work: impl FnMut() -> T) -> (T, Duration, Duration) {
    let mut times = Vec::with_capacity(RUNS);
    let mut last = None;
    for _ in 0..RUNS {
        let started = Instant::now();
        let value = black_box(work());
        times.push(started.elapsed());
        last = Some(value);
    }
    times.sort();
    (
        last.expect("at least one run"),
        times[0],
        times[times.len() / 2],
    )
}

fn main() -> ExitCode {
    let started = Instant::now();
    let mut terminal = build();
    println!(
        "workload: {COLS}x{ROWS}, scrollback {SCROLLBACK}, history {}, {} blocks, built in {:?}",
        terminal.history(),
        terminal.command_blocks().len(),
        started.elapsed()
    );
    let mut failed = false;

    // Warm up highlighting and other lazily initialized state.
    black_box(terminal.snapshot());
    let started = Instant::now();
    for _ in 0..1_000 {
        black_box(terminal.snapshot());
    }
    println!("1000 viewport snapshots: {:?}", started.elapsed());

    let (hits, fastest, median) = timed(|| {
        terminal
            .search_history_positions(HISTORY_QUERY, SearchOptions::literal())
            .expect("a literal query compiles")
    });
    let retained = hits.capacity() * size_of::<HistoryPosition>();
    println!(
        "full history search {HISTORY_QUERY:?}: {} hits, fastest {fastest:?}, median {median:?} over {RUNS} runs, {retained} bytes of result storage",
        hits.len()
    );
    let lines = grid_lines(&mut terminal);
    let expected = naive_history_hits(&lines, HISTORY_QUERY);
    if hits.len() == expected {
        println!(
            "  reference: {expected} hits over {} grid lines, match",
            lines.len()
        );
    } else {
        println!(
            "  reference: {expected} hits over {} grid lines, MISMATCH",
            lines.len()
        );
        failed = true;
    }

    let blocks = terminal.command_blocks();
    let (found, fastest, median) = timed(|| block_ids(&terminal, BLOCK_QUERY));
    println!(
        "block search {BLOCK_QUERY:?}: {} blocks, fastest {fastest:?}, median {median:?} over {RUNS} runs",
        found.len()
    );
    let expected = naive_block_ids(&blocks, BLOCK_QUERY);
    if found == expected {
        println!("  reference: {} blocks, match", expected.len());
    } else {
        println!("  reference: {} blocks, MISMATCH", expected.len());
        failed = true;
    }

    let (listed, fastest, median) = timed(|| block_ids(&terminal, ""));
    println!(
        "block id listing: {} ids, fastest {fastest:?}, median {median:?} over {RUNS} runs",
        listed.len()
    );
    let expected = naive_block_ids(&blocks, "");
    if listed == expected {
        println!("  reference: {} ids, match", expected.len());
    } else {
        println!("  reference: {} ids, MISMATCH", expected.len());
        failed = true;
    }

    // A width change re-wraps the whole history and re-anchors it.
    let started = Instant::now();
    terminal.resize(GridSize::new(COLS - 1, ROWS));
    let narrower = started.elapsed();
    let started = Instant::now();
    terminal.resize(GridSize::new(COLS, ROWS));
    println!(
        "resize to {} and back to {COLS} columns: {narrower:?}, {:?}",
        COLS - 1,
        started.elapsed()
    );

    if failed {
        println!("result: a search disagreed with its reference");
        ExitCode::FAILURE
    } else {
        println!("result: every count matches its reference");
        ExitCode::SUCCESS
    }
}
