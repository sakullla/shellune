//! Shellune application entry point.
//!
//! The binary only wires the process up: the GPUI shell lives in [`app`] and the
//! render-independent domain model lives in the `shellune-core` crate.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();

    // The `mcp-stdio` bridge subcommand runs headlessly over stdin/stdout before
    // GPUI initialization so external MCP clients (Claude Desktop, Cursor, Codex,
    // etc.) can connect without launching a second window (R7, ADR-4).
    if let Some(code) = dispatch_mcp_stdio(&arguments) {
        std::process::exit(code);
    }

    // The capture probe is a second entry of the same binary, and only when the
    // feature is asked for: a normal launch never sees it (R1).
    #[cfg(feature = "ui-capture")]
    {
        if app::capture::invoked(&arguments) {
            std::process::exit(app::capture::main(arguments));
        }
    }
    app::run();
}

/// Dispatches `shellune mcp-stdio ...` before GPUI starts, returning `Some(exit_code)`
/// when the subcommand was invoked and `None` for normal GUI launches (R7, ADR-4).
fn dispatch_mcp_stdio(arguments: &[String]) -> Option<i32> {
    if arguments.first().map(String::as_str) != Some("mcp-stdio") {
        return None;
    }
    let bridge_args = &arguments[1..];
    if bridge_args.iter().any(|arg| arg == "--help" || arg == "-h") {
        eprintln!(
            "Usage: shellune mcp-stdio --url http://127.0.0.1:<PORT>/mcp [--token-env SHELLUNE_MCP_TOKEN] [--timeout-secs 150]"
        );
        return Some(0);
    }
    match shellune_mcp::parse_stdio_bridge_args(bridge_args) {
        Ok(config) => match shellune_mcp::run_stdio_bridge(&config) {
            Ok(()) => Some(0),
            Err(error) => {
                eprintln!("shellune mcp-stdio: {error}");
                Some(1)
            }
        },
        Err(error) => {
            eprintln!("shellune mcp-stdio: {error}");
            Some(2)
        }
    }
}

#[cfg(test)]
mod main_tests {
    use super::dispatch_mcp_stdio;

    #[test]
    fn normal_gui_launch_and_unknown_args_do_not_intercept_mcp_stdio() {
        assert_eq!(dispatch_mcp_stdio(&[]), None);
        assert_eq!(dispatch_mcp_stdio(&["--capture".to_owned()]), None);
    }

    #[test]
    fn mcp_stdio_subcommand_handles_help_and_rejects_bad_arguments() {
        assert_eq!(
            dispatch_mcp_stdio(&["mcp-stdio".to_owned(), "--help".to_owned()]),
            Some(0)
        );
        assert_eq!(
            dispatch_mcp_stdio(&[
                "mcp-stdio".to_owned(),
                "--url".to_owned(),
                "http://example.com/mcp".to_owned(),
            ]),
            Some(2)
        );
        assert_eq!(
            dispatch_mcp_stdio(&[
                "mcp-stdio".to_owned(),
                "--url".to_owned(),
                "http://127.0.0.1:9999/mcp".to_owned(),
                "--token".to_owned(),
                "never-on-cli".to_owned(),
            ]),
            Some(2)
        );
    }
}
