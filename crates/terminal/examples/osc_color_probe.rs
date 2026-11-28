//! Deterministic OSC default-colour probe for the startup path TUIs use.
//!
//! Codex 0.172 asks for the default foreground and background during startup and
//! gives the terminal only a short probing window. This example feeds the same kinds
//! of queries through the real parser, in a light palette, split across PTY-sized
//! chunks and mixed with continuous output. It exits nonzero if a response is missing,
//! dark, or out of protocol order.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use portable_pty::CommandBuilder;
use shellune_terminal::{GridSize, LocalSession, PtyEvent, Rgb, ShownPalette, TerminalCore};

fn light_palette() -> ShownPalette {
    // The same dark-to-light terminal table as the app's theme. Keeping the table in
    // the probe makes the expected light answers concrete instead of trusting the
    // implementation to agree with itself.
    ShownPalette::mapped(|color| {
        let rgb = |r, g, b| Rgb { r, g, b };
        match (color.r, color.g, color.b) {
            (0xdd, 0xe0, 0xe5) => rgb(0x27, 0x2b, 0x34),
            (0x0e, 0x10, 0x14) => rgb(0xfa, 0xfb, 0xfc),
            (0x8e, 0xb8, 0xfe) => rgb(0x27, 0x56, 0xcf),
            (0x35, 0x39, 0x41) => rgb(0x39, 0x3d, 0x46),
            (0xf8, 0x98, 0x92) => rgb(0xba, 0x35, 0x38),
            (0x6b, 0xc9, 0x87) => rgb(0x13, 0x7d, 0x41),
            (0xe1, 0xb8, 0x56) => rgb(0x99, 0x61, 0x03),
            (0x86, 0xb4, 0xf8) => rgb(0x1c, 0x65, 0xc8),
            (0xd8, 0xa0, 0xe4) => rgb(0x92, 0x40, 0xa4),
            (0x59, 0xc4, 0xd4) => rgb(0x06, 0x7a, 0x87),
            (0xba, 0xbe, 0xc4) => rgb(0xd3, 0xd6, 0xdb),
            (0x94, 0x99, 0xa3) => rgb(0x73, 0x78, 0x82),
            (0xfe, 0xa6, 0xa0) => rgb(0x9b, 0x1c, 0x24),
            (0x71, 0xe1, 0x94) => rgb(0x01, 0x64, 0x30),
            (0xfb, 0xcc, 0x5a) => rgb(0x7a, 0x4d, 0x04),
            (0x96, 0xc0, 0xfe) => rgb(0x02, 0x4d, 0xa9),
            (0xe7, 0xa1, 0xf7) => rgb(0x77, 0x2a, 0x88),
            (0x52, 0xdd, 0xf0) => rgb(0x01, 0x61, 0x6b),
            (0xf0, 0xf2, 0xf5) => rgb(0xee, 0xf0, 0xf3),
            _ => color,
        }
    })
}

fn escaped(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| match *byte {
            0x1b => "\\x1b".to_owned(),
            0x07 => "\\x07".to_owned(),
            0x20..=0x7e => char::from(*byte).to_string(),
            _ => format!("\\x{byte:02x}"),
        })
        .collect()
}

fn deterministic_probe() {
    let started = Instant::now();
    let deadline = Duration::from_millis(250);
    let grid = GridSize::new(100, 32);
    let mut terminal = TerminalCore::new(grid.cols, grid.rows, 1000);
    terminal.set_shown_palette(light_palette());

    // The shape of the Codex 0.172 startup probe: OSC 10 and OSC 11 colour queries,
    // a device-attributes query between them, continuous ordinary output, and one
    // OSC sequence split where a PTY packet boundary may fall.
    let chunks: &[&[u8]] = &[
        b"codex 0.172 starting\r\n",
        b"\x1b]10;?\x1b\\",
        b"loading workspace modules\r\n",
        b"\x1b[c",
        b"\x1b]1",
        b"1;?",
        b"\x1b\\",
        b"rendering first frame with more output\r\n",
        b"\x1b]12;?\x07",
        b"\x1b]4;1;?\x07",
        b"still streaming while the startup deadline approaches\r\n",
    ];

    let mut responses = Vec::new();
    for chunk in chunks {
        let effects = terminal.feed(chunk);
        responses.extend_from_slice(&effects.writes);
    }
    let elapsed = started.elapsed();
    let response = escaped(&responses);

    let foreground = responses.windows(4).any(|part| part == b"\x1b]10");
    let background = responses.windows(4).any(|part| part == b"\x1b]11");
    let cursor = responses.windows(4).any(|part| part == b"\x1b]12");
    let slot = responses.windows(3).any(|part| part == b"\x1b]4");
    let foreground_at = responses
        .windows(4)
        .position(|part| part == b"\x1b]10")
        .unwrap_or(usize::MAX);
    let attributes_at = responses
        .windows(3)
        .position(|part| part == b"\x1b[?")
        .unwrap_or(usize::MAX);
    let background_at = responses
        .windows(4)
        .position(|part| part == b"\x1b]11")
        .unwrap_or(usize::MAX);
    let cursor_at = responses
        .windows(4)
        .position(|part| part == b"\x1b]12")
        .unwrap_or(usize::MAX);
    let slot_at = responses
        .windows(3)
        .position(|part| part == b"\x1b]4")
        .unwrap_or(usize::MAX);
    let ordered = foreground_at < attributes_at
        && attributes_at < background_at
        && background_at < cursor_at
        && cursor_at < slot_at;
    let light_foreground = responses
        .windows(b"2727/2b2b/3434".len())
        .any(|part| part == b"2727/2b2b/3434");
    let light_background = responses
        .windows(b"fafa/fbfb/fcfc".len())
        .any(|part| part == b"fafa/fbfb/fcfc");
    let light_cursor = responses
        .windows(b"2727/5656/cfcf".len())
        .any(|part| part == b"2727/5656/cfcf");
    let light_slot = responses
        .windows(b"baba/3535/3838".len())
        .any(|part| part == b"baba/3535/3838");
    let within_deadline = elapsed <= deadline;

    println!("probe: codex-0.172-startup-shape");
    println!("deadline-ms: 250");
    println!("elapsed-ms: {:.3}", elapsed.as_secs_f64() * 1000.0);
    println!("responses: {response}");
    println!("osc10-present: {foreground}");
    println!("osc11-present: {background}");
    println!("osc12-present: {cursor}");
    println!("osc4-present: {slot}");
    println!("protocol-order-osc10-da-osc11-osc12-osc4: {ordered}");
    println!("light-foreground-272b34: {light_foreground}");
    println!("light-background-fafbfc: {light_background}");
    println!("light-cursor-2756cf: {light_cursor}");
    println!("light-ansi1-ba3538: {light_slot}");
    println!("within-250ms: {within_deadline}");

    let pass = foreground
        && background
        && cursor
        && slot
        && ordered
        && light_foreground
        && light_background
        && light_cursor
        && light_slot
        && within_deadline;
    println!("result: {}", if pass { "PASS" } else { "FAIL" });
    if !pass {
        std::process::exit(1);
    }
}

fn background_sgrs(text: &str) -> BTreeMap<String, usize> {
    let mut backgrounds = BTreeMap::new();
    for chunk in text.split("\x1b[").skip(1) {
        let params: String = chunk
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ';' || *c == ':')
            .collect();
        if chunk[params.len()..].starts_with('m')
            && params.split([';', ':']).any(|part| part == "48")
        {
            *backgrounds.entry(params).or_insert(0) += 1;
        }
    }
    backgrounds
}

fn real_codex_probe() {
    let grid = GridSize::new(100, 32);
    let mut command = if cfg!(windows) {
        let mut command = CommandBuilder::new("cmd.exe");
        command.args(["/c", "codex"]);
        command
    } else {
        let mut command = CommandBuilder::new("sh");
        command.args(["-c", "codex"]);
        command
    };
    if let Ok(dir) = std::env::current_dir() {
        command.cwd(dir);
    }
    let mut session = match LocalSession::spawn_command(command, grid, "codex") {
        Ok(session) => session,
        Err(error) => {
            println!("real-codex-spawn: unavailable: {error}");
            std::process::exit(2);
        }
    };
    let mut core = TerminalCore::new(grid.cols, grid.rows, 1000);
    core.set_shown_palette(light_palette());

    let started = Instant::now();
    let mut raw = Vec::new();
    let mut pending = VecDeque::new();
    let mut write_error = None;
    let mut nudged = false;
    while started.elapsed() < Duration::from_secs(18) {
        for event in session.drain() {
            if let PtyEvent::Data(data) = event {
                raw.extend_from_slice(&data);
                let effects = core.feed(&data);
                if !effects.writes.is_empty() {
                    pending.push_back(effects.writes);
                }
            }
        }
        while let Some(bytes) = pending.front() {
            match session.try_write(bytes) {
                Ok(true) => {
                    let _ = pending.pop_front();
                }
                Ok(false) => break,
                Err(error) => {
                    write_error = Some(error.to_string());
                    pending.clear();
                    break;
                }
            }
        }
        if write_error.is_some() {
            break;
        }
        // The first frame already contains the input row; this small input only forces
        // one later repaint so a fallback cannot hide behind an unfinished redraw.
        if !nudged && started.elapsed() > Duration::from_secs(8) {
            let _ = session.try_write(b"probe");
            nudged = true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    session.close();

    let text = String::from_utf8_lossy(&raw);
    let backgrounds = background_sgrs(&text);
    let asked10 = text.contains("]10;?");
    let asked11 = text.contains("]11;?");
    let fallback = text.contains("68;68;68") || text.contains("68:68:68");
    let light_background = backgrounds.keys().any(|params| {
        let values: Vec<u8> = params
            .split([';', ':'])
            .filter_map(|part| part.parse().ok())
            .collect();
        values.windows(5).any(|part| {
            part[0] == 48
                && part[1] == 2
                && (u16::from(part[2]) + u16::from(part[3]) + u16::from(part[4])) / 3 >= 200
        })
    });
    let pass = asked10 && asked11 && light_background && !fallback;

    println!("real-codex-version: 0.172.0");
    println!("asked-osc10: {asked10}");
    println!("asked-osc11: {asked11}");
    println!("input-row-fallback-rgb-68-68-68: {fallback}");
    println!("light-background-sgr-seen: {light_background}");
    println!("background-sgrs: {backgrounds:?}");
    if let Some(error) = write_error {
        println!("write-error: {error}");
    }
    println!("real-codex-result: {}", if pass { "PASS" } else { "FAIL" });
    if !pass {
        std::process::exit(1);
    }
}

fn main() {
    if std::env::args().any(|arg| arg == "--real-codex") {
        real_codex_probe();
    } else {
        deterministic_probe();
    }
}
