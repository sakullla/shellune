#!/usr/bin/env python3
"""Count the Rust tests in the source tree and fail when there are too many.

The count is taken from the source, not from a test run: a test counts when it is
ignored, and when it is compiled only on another platform or with another feature, so
every machine reports the same number. One function is one test, however many attributes
it carries. An attribute counts when its path ends in "test" ("#[test]",
"#[gpui::test(iterations = 5)]", "#[tokio::test]"), also inside "#[cfg_attr(..)]".
Comments and string literals are not source. "#[test]" in a macro body counts once, not
once per use of the macro. The root "vendor" directory is never read.

Attributes and macros that turn one function into several tests ("#[rstest]",
"#[test_case(..)]", "quickcheck!") are an error: their tests cannot be counted from the
source, and they would be a way around the limit. Use a table inside one test.

Usage:

    python3 scripts/check-tests.py                      # src, crates and tests, limit 500
    python3 scripts/check-tests.py --files              # one line per file
    python3 scripts/check-tests.py --limit 140 src/app/tests.rs src/app/tests
    python3 scripts/check-tests.py --self-test

Exit code: 0 within the limit, 1 above it, 2 when the count cannot be trusted.
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

LIMIT = 500
ROOTS = ("src", "crates")
# The application may have no integration tests of its own.
OPTIONAL_ROOTS = ("tests",)
GENERATORS = {"rstest", "rstest_parametrize", "test_case", "test_matrix", "parameterized", "parameterized_test",
              "quickcheck", "wasm_bindgen_test", "dir_test", "test_resources"}
GENERATOR_MACRO = re.compile(r"\bquickcheck\s*!")

# Everything that can hide or fake an attribute. A lifetime never matches the character
# literal: it has no closing quote right after one character.
TOKEN = re.compile(
    r"""//[^\n]*
      | /\*
      | \b(?:br|cr|r)(?P<hashes>\#*)".*?"(?P=hashes)
      | "(?:\\.|[^"\\])*"
      | '(?:\\(?:u\{[^}]*\}|x..|.)|[^\\'\n])'
    """,
    re.DOTALL | re.VERBOSE,
)
COMMENT_EDGE = re.compile(r"/\*|\*/")
ATTRIBUTE = re.compile(r"#\s*\[")
PATH = re.compile(r"\s*(?:unsafe\s*\(\s*)?(?:::\s*)?(\w+(?:\s*::\s*\w+)*)")


class CountError(Exception):
    """The source cannot be counted reliably."""


def comment_end(text: str, start: int) -> int:
    """The end of the block comment opening at start; Rust block comments nest."""
    depth = 0
    for edge in COMMENT_EDGE.finditer(text, start):
        depth += 1 if edge.group() == "/*" else -1
        if depth == 0:
            return edge.end()
    return len(text)


def strip(text: str) -> str:
    """The source without comments and literals."""
    kept = []
    position = 0
    while token := TOKEN.search(text, position):
        kept.append(text[position:token.start()])
        kept.append(" ")
        block = token.group() == "/*"
        position = comment_end(text, token.start()) if block else token.end()
    kept.append(text[position:])
    return "".join(kept)


def closing(text: str, start: int) -> int:
    """The index of the bracket closing the one at start, or -1."""
    depth = 0
    for index in range(start, len(text)):
        if text[index] in "([{":
            depth += 1
        elif text[index] in ")]}":
            depth -= 1
            if depth == 0:
                return index
    return -1


def split_arguments(text: str) -> list[str]:
    parts = [""]
    depth = 0
    for char in text:
        depth += (char in "([{") - (char in ")]}")
        if char == "," and depth == 0:
            parts.append("")
        else:
            parts[-1] += char
    return parts


def names(attribute: str) -> set[str]:
    """The last path segment of an attribute, and of those a cfg_attr applies."""
    path = PATH.match(attribute)
    if not path:
        return set()
    name = path.group(1).split("::")[-1].strip()
    if name != "cfg_attr":
        return {name}
    start = attribute.find("(", path.end())
    if start < 0:
        return set()
    applied = split_arguments(attribute[start + 1:closing(attribute, start)])[1:]
    return set().union(*(names(part) for part in applied))


def count(source: str) -> tuple[int, int]:
    """The number of tests in a source file, and how many of them are ignored."""
    text = strip(source)
    if GENERATOR_MACRO.search(text):
        raise CountError("quickcheck! generates tests that cannot be counted; write a #[test] with a table")
    tests = ignored = position = 0
    while attribute := ATTRIBUTE.search(text, position):
        # All attributes in front of one item describe one test.
        found: set[str] = set()
        while attribute:
            start = attribute.end() - 1
            end = closing(text, start)
            if end < 0:
                raise CountError("an attribute is never closed")
            found |= names(text[start + 1:end])
            position = end + 1
            while position < len(text) and text[position].isspace():
                position += 1
            attribute = ATTRIBUTE.match(text, position)
        if generators := sorted(found & GENERATORS):
            raise CountError(f"#[{generators[0]}] generates tests that cannot be counted; "
                             "write a #[test] with a table")
        if "test" in found:
            tests += 1
            ignored += "ignore" in found
    return tests, ignored


def rust_files(root: Path, paths: list[str]) -> list[Path]:
    files: set[Path] = set()
    for name in paths:
        path = (root / name).resolve()
        if not path.is_relative_to(root):
            raise CountError(f"{name} is outside {root}")
        if path.is_file():
            files.add(path)
        elif path.is_dir():
            files.update(
                file for file in path.rglob("*.rs")
                # A crate built on its own may have generated sources beside it.
                if not any((parent / "CACHEDIR.TAG").exists() for parent in file.parents
                           if parent.is_relative_to(path))
            )
        else:
            raise CountError(f"{name} does not exist")
    return sorted(files)


def group(file: Path) -> str:
    """A crate is one line; the application is one line per directory."""
    if file.parts[0] == "crates" and len(file.parts) > 2:
        return "/".join(file.parts[:2])
    return file.parent.as_posix()


def run(root: Path, paths: list[str] | None, limit: int, per_file: bool) -> int:
    root = root.resolve()
    if not paths:
        paths = [*ROOTS, *(name for name in OPTIONAL_ROOTS if (root / name).exists())]
    rows: dict[str, list[int]] = defaultdict(lambda: [0, 0])
    try:
        files = rust_files(root, paths)
        for file in files:
            relative = file.relative_to(root)
            try:
                tests, ignored = count(file.read_text(encoding="utf-8"))
            except (CountError, UnicodeDecodeError) as error:
                raise CountError(f"{relative}: {error}") from error
            if tests:
                row = rows[relative.as_posix() if per_file else group(relative)]
                row[0] += tests
                row[1] += ignored
        total = sum(row[0] for row in rows.values())
        if total == 0:
            # A guard that finds nothing has lost its target, it has not passed.
            raise CountError(f"no test found in {len(files)} files")
    except (CountError, OSError) as error:
        print(f"check-tests: {error}", file=sys.stderr)
        return 2

    for name, (tests, ignored) in sorted(rows.items()):
        print(f"{tests:6}  {name}" + (f"  ({ignored} ignored)" if ignored else ""))
    skipped = sum(row[1] for row in rows.values())
    print(f"{total:6}  total ({skipped} ignored), limit {limit}")
    if total > limit:
        print(f"check-tests: {total - limit} tests over the limit of {limit}; merge or "
              "remove tests instead of raising it", file=sys.stderr)
        return 1
    return 0


# name, source, tests, ignored
CASES = [
    ("plain", "#[test]\nfn a() {}", 1, 0),
    ("gpui", "#[gpui::test]\nasync fn a(cx: &mut TestAppContext) {}", 1, 0),
    ("tokio", "#[tokio::test]\nasync fn a() {}", 1, 0),
    ("arguments", '#[tokio::test(flavor = "multi_thread", worker_threads = 2)]\nasync fn a() {}\n'
                  "#[gpui::test(iterations = 5)]\nfn b() {}", 2, 0),
    ("argument with brackets", '#[gpui::test(seeds = [1, 2], name = "]")]\nfn a() {}', 1, 0),
    ("spread over lines", "#[\n    tokio::test(\n        start_paused = true\n    )\n]\nasync fn a() {}", 1, 0),
    ("leading path and spaces", "# [ ::core::prelude::v1::test ]\nfn a() {}", 1, 0),
    ("several attributes", '#[cfg(unix)]\n#[test]\n#[ignore = "needs sshd"]\n#[should_panic]\nfn a() {}', 1, 1),
    ("attributes on one line", "#[test] #[ignore] fn a() {} #[test] fn b() {}", 2, 1),
    ("comment between attributes", "#[test]\n// why\n/* and */\n#[ignore]\nfn a() {}", 1, 1),
    ("platform gate", '#[cfg(target_os = "windows")]\n#[test]\nfn a() {}', 1, 0),
    ("cfg_attr", "#[cfg_attr(all(unix, feature = \"x\"), tokio::test, ignore)]\nfn a() {}", 1, 1),
    ("cfg_attr condition", "#[cfg_attr(test, allow(dead_code))]\nfn a() {}", 0, 0),
    ("cfg and similar names", "#[cfg(test)]\nmod tests {}\n#[test_only]\nfn a() {}\n#[test::other]\nfn b() {}", 0, 0),
    ("inner attribute", "#![cfg(test)]\n#![test]\nfn a() {}", 0, 0),
    ("line and doc comments", "// #[test]\n/// #[test]\n//! #[test]\nfn a() {}", 0, 0),
    ("nested block comment", "/* /* #[test] */ #[test] */\n#[test]\nfn a() {}", 1, 0),
    ("strings", 'const A: &str = "\\"#[test]"; const B: &str = r##"#[test]"#[test]"##; const C: &[u8] = b"#[test]";', 0, 0),
    ("quote characters", "const A: char = '\"';\n#[test]\nfn a() {}\nconst B: char = '\\'';\n#[test]\nfn b() {}", 2, 0),
    ("comment marks in a string", 'const A: &str = "/*";\n#[test]\nfn a() {}\nconst B: &str = "//"; #[test] fn b() {}', 2, 0),
    ("lifetimes", "fn a<'a, 'b>(x: &'a str, y: &'b str) {}\n#[test]\nfn b() {}", 1, 0),
    ("raw identifier", "fn r#type() {}\n#[test]\nfn r#match() {}", 1, 0),
]

# Sources that must be refused instead of counted.
REFUSED = [
    ("rstest", "#[rstest]\n#[case(1)]\n#[case(2)]\nfn a(#[case] x: u8) {}"),
    ("rstest with a path", "#[rstest::rstest]\nfn a() {}"),
    ("test_case", "#[test_case(1; \"one\")]\n#[test_case(2)]\nfn a(x: u8) {}"),
    ("test_case on a test", "#[test_case::test_case(1)]\n#[tokio::test]\nasync fn a(x: u8) {}"),
    ("generator in cfg_attr", "#[cfg_attr(unix, test_matrix([1, 2]))]\nfn a(x: u8) {}"),
    ("quickcheck macro", "quickcheck! { fn a(x: u8) -> bool { true } }"),
    ("an open attribute", "#[test\nfn a() {}"),
]


def self_test() -> int:
    failures = []
    for name, source in REFUSED:
        try:
            failures.append(f"{name}: expected an error, counted {count(source)}")
        except CountError:
            pass
    for name, source, tests, ignored in CASES:
        found = count(source)
        if found != (tests, ignored):
            failures.append(f"{name}: expected {(tests, ignored)}, counted {found}")

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        sources = {
            "src/app/tests.rs": "#[test]\nfn a() {}",
            "crates/core/src/lib.rs": "#[test]\n#[ignore]\nfn a() {}",
            "tests/ssh.rs": "#[test]\nfn a() {}",
            "vendor/x/src/lib.rs": "#[test]\nfn a() {}",
            "crates/core/target/debug/out.rs": "#[test]\nfn a() {}",
            "crates/core/target/CACHEDIR.TAG": "",
            "empty/lib.rs": "fn a() {}",
        }
        for name, source in sources.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(source, encoding="utf-8")
        for name, paths, limit, expected in [
            ("at the limit", None, 3, 0),
            ("above the limit", None, 2, 1),
            ("a path given twice", ["src", "src/app/tests.rs"], 1, 0),
            ("a missing directory", ["src", "gone"], 3, 2),
            ("no test at all", ["empty"], 3, 2),
        ]:
            print(f"-- {name}: exit code {expected} expected", flush=True)
            code = run(root, paths, limit, False)
            if code != expected:
                failures.append(f"{name}: expected exit code {expected}, got {code}")
        (root / "tests/ssh.rs").unlink()
        (root / "tests").rmdir()
        if run(root, None, 2, False) != 0:
            failures.append("the application without a tests directory: expected exit code 0")
        if run(root, ["src", "tests"], 2, False) != 2:
            failures.append("a tests directory asked for by name: expected exit code 2")

    for failure in failures:
        print("self-test: " + failure, file=sys.stderr)
    print(f"self-test: {'FAILED' if failures else 'passed'}")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Count the Rust tests and enforce the limit.")
    parser.add_argument("paths", nargs="*",
                        help="files or directories, relative to the repository (default: src, crates and, "
                             "if it exists, tests)")
    parser.add_argument("--limit", type=int, default=LIMIT, help="the most tests allowed (default: %(default)s)")
    parser.add_argument("--files", action="store_true", help="list every file instead of every directory")
    parser.add_argument("--self-test", action="store_true", help="check the counting rules and exit")
    arguments = parser.parse_args()
    if arguments.self_test:
        return self_test()
    return run(Path(__file__).resolve().parent.parent, arguments.paths, arguments.limit, arguments.files)


if __name__ == "__main__":
    sys.exit(main())
