//! How much memory the scrollback of one terminal takes, for kinds of output.
//! Counts allocated bytes; does not measure what the allocator keeps back.
use shellune_terminal::TerminalCore;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

static LIVE: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every call goes to the system allocator unchanged; only sizes are counted.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn main() {
    let cols = 140;
    let lines: [(&str, String); 5] = [
        ("empty", String::new()),
        ("short (14 columns)", "line 12345 ok\r\n".to_owned()),
        (
            "log (72 columns)",
            "2026-11-16 INFO request completed status=200 elapsed=12ms payload=sample\r\n"
                .to_owned(),
        ),
        (
            "full width",
            format!("{}\r\n", &"0123456789".repeat(cols)[..cols]),
        ),
        ("blank", "\r\n".to_owned()),
    ];
    for (name, line) in lines {
        let before = LIVE.load(Ordering::Relaxed);
        let mut terminal = TerminalCore::new(cols, 40, 10_000);
        terminal.feed(line.repeat(20_000).as_bytes());
        let used = LIVE.load(Ordering::Relaxed) - before;
        println!(
            "{name}: {:.1} MB for {} lines of history",
            used as f64 / 1e6,
            terminal.history()
        );
    }
}
