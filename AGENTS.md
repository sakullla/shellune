# Repository Guidelines

## Project Structure

Shellune is a Rust 2024 workspace. The desktop application starts in `src/main.rs`, and its GPUI views live in `src/app/`. Application logic and copy that need no GPUI live in `crates/app-model/`, which `src/app/` re-exports. Put shared domain types in `crates/core/` and terminal emulation or local shell handling in `crates/terminal/`. SSH and SFTP share `crates/ssh/`. RDP and VNC share `crates/desktop/`. Serial sessions, storage, sync, and updates each have their own crate under `crates/`.

Application icons live in `assets/icons/`. Platform installers and release tooling live in `packaging/`. See `vendor/README.md` for the patches carried by vendored dependencies.

## Build and Development Commands

Run commands from the repository root using the toolchain pinned in `rust-toolchain.toml`. On Linux, consult `.github/workflows/ci.yml` for graphics headers and integration test dependencies.

- `cargo build --workspace` builds the application and workspace crates.
- `cargo run` launches the desktop application.
- `cargo fmt --all -- --check` checks formatting. Use `cargo fmt --all` to apply it.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings` runs the CI lint check.
- `python3 scripts/test-changed.py` checks and tests what your uncommitted changes affect.
- `python3 scripts/capture-ui.py --quick` takes screenshots. Add `--no-build` to reuse the last build.

Pass `--all-features` to daily `check`, `clippy`, and `test` commands so they share build output. Releases use the default features, which CI checks once separately.

## Coding Style

Use four-space indentation and rustfmt. Use `snake_case` for modules and functions, `UpperCamelCase` for types, and `SCREAMING_SNAKE_CASE` for constants. Keep transport details in the crate that owns the protocol so shared models can be tested without opening a connection or window.

## Testing

Keep unit tests beside the implementation in `#[cfg(test)]` modules. Use the GPUI test harness for window interactions. Place integration tests in the owning crate’s `tests/` directory, as a module of an existing test program where possible. Name files by feature, such as `crates/ssh/tests/ssh/forwarding.rs`, and test functions by expected behavior, such as `a_changed_identity_states_both_fingerprints_and_stays_failed`.

For daily work, test only what a change affects:

- `python3 scripts/test-changed.py --dry-run` shows the affected crates and the commands. Without `--dry-run` it runs them.
- `python3 scripts/test-changed.py --base main` covers the whole branch.
- `cargo test -p shellune-core --all-features` tests one crate.

Run the full suite, `cargo test --workspace --all-features`, only before a delivery. CI always runs it on Windows, macOS, and Linux.

The repository holds at most 500 tests, including ignored and platform-specific ones. `python3 scripts/check-tests.py` counts them, and CI fails above the limit. Cover new behavior by extending an existing test, for example with another named case in its table, before adding a new one.

RDP and VNC protocol tests run by default. Only the tests against configured real endpoints are opt-in: `cargo test -p shellune-desktop --all-features --test endpoints -- --ignored --nocapture`. SSH tests that need a real `sshd` print `NOT RUN` when the machine cannot start one. Do not count those as passed.

Before deleting code behind a platform `cfg`, or code that looks unused on your machine, search for its users on the other platforms. To check the Windows code of every crate except the application from another system, install the target with `rustup target add x86_64-pc-windows-gnu --toolchain stable` and a MinGW-w64 C compiler, then run:

`cargo +stable check --target x86_64-pc-windows-gnu --tests --workspace --exclude shellune --all-features`

This compiles without running anything. The application and Linux are checked in CI.

## Commits and Pull Requests

Follow the history’s `type(scope): summary` pattern, for example `fix(desktop): stabilize idle VNC reads on Windows`. Omit the scope for cross-cutting changes. In a pull request, describe the observable change and list the checks and platforms tested. Link a related issue when available and include a screenshot for visible UI changes.
