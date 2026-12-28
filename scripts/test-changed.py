#!/usr/bin/env python3
"""Check and test only what a change can affect.

The changed files come from Git: everything that differs from --base in the working tree,
staged or not, plus untracked files. The default base is HEAD, that is, the uncommitted
work; "--base main" takes the whole branch, from where it left main. The crates and their
dependencies come from "cargo metadata", so a new crate needs no change here.

    a file of a crate           that crate and every crate that depends on it
    its tests/, examples/       that crate alone: nothing else compiles them
    src/ of the application     the application, narrowed to the test modules of the
                                feature when FEATURES knows it, otherwise all its tests
    tests/ of the application   all tests of the application
    crates/app-model/src/       that crate, and the application narrowed in the same way
    scripts/*.py                the script's own --self-test
    docs/, *.md, LICENSE        nothing, outside a crate
    a .rs file of no crate      the whole workspace
    another file                the crates whose sources name the file or its directory
    Cargo.toml (any), Cargo.lock, toolchain, .cargo/, vendor/, .github/, and every file
    that fits nowhere above     the whole workspace

Narrowing the application is a judgement, not a proof: a feature can break another one.
A test module is only named when src/app/tests.rs declares it and it holds a test that
runs; otherwise all tests of the application run, so a filter never passes on nothing.
The whole suite still runs before a delivery (--all) and in CI.

Usage:

    python3 scripts/test-changed.py --dry-run         # show the scope, run nothing
    python3 scripts/test-changed.py                   # check, then test
    python3 scripts/test-changed.py --base main
    python3 scripts/test-changed.py --all             # the whole workspace
    python3 scripts/test-changed.py --self-test

CARGO_TARGET_DIR and the other Cargo variables apply as always. Exit code: 0 when all
passed or nothing had to run, 2 when the scope cannot be determined, otherwise the exit
code of the command that failed.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

# A change to one of these can alter how every crate is built.
FULL_NAMES = {"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml",
              "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml"}
FULL_DIRECTORIES = {"vendor", ".github", ".cargo"}
UNTESTED_NAMES = {"LICENSE", ".gitignore"}
# Cargo compiles these for the crate itself only.
OWN_DIRECTORIES = {"tests", "examples", "benches"}

# The window tests (src/app/tests/<name>.rs) of each feature of the application. A
# feature is the first name of a path below src/app, src/app/view or crates/app-model/src:
# view/batch/editor.rs belongs to "batch". The tests inside the feature's own files are
# always added. Leave out what several features share (theme, components, copy, workspace,
# view, ...): a missing entry runs every test of the application. --self-test checks that
# every feature has a source file and every module a test that runs.
FEATURES = {
    "ai": ["ai_mention_diff_ux", "ai_ux", "file_search", "inline_ai_ux", "menus_redesign_ux",
           "side_panels_ux", "tool_policy_ux", "workspace_polish_ux"],
    "backup": ["backup_sync", "backup_ux", "vault"],
    "batch": ["batch"],
    "desktop": ["desktop", "reconnect", "vault"],
    "desktop_clipboard": ["desktop"],
    "file_bookmarks": ["file_search", "transfers"],
    "file_browser": ["close_ux", "file_search", "sftp_ux", "transfer_queue", "transfers"],
    "file_search": ["file_search"],
    "files": ["close_ux", "file_search", "sftp_ux", "transfer_queue", "transfers"],
    "forwarding": ["hosts", "terminal_ops_ux", "tunnels"],
    "home": ["foundation_ux", "home_list_ux", "host_dialog_ux", "hosts", "shell_chrome_ux"],
    "host_dialog": ["backup_sync", "connection_ux", "host_dialog_ux", "host_identity",
                    "hosts", "terminal_linkage_ux", "vault"],
    "inband": ["inband"],
    "mcp": ["mcp", "tool_policy_ux", "workspace_polish_ux"],
    "mcp_client": ["mcp", "tool_policy_ux"],
    "monitor": ["monitor_ux", "workspace_polish_ux"],
    "notes": ["ai_ux", "side_panels_ux", "tool_policy_ux"],
    "paste": ["paste_ux", "terminal_ops_ux"],
    "proxy_bridge": ["desktop"],
    "security": ["ai_ux", "backup_sync", "host_identity", "trusted_hosts", "vault",
                 "vault_library", "windows"],
    "snippet_use": ["paste_ux", "terminal_ops_ux"],
    "snippets": ["paste_ux", "terminal_ops_ux"],
    "sync": ["backup_sync", "backup_ux", "vault"],
    "telnet": ["reconnect"],
    "tool_policy": ["ai_mention_diff_ux", "mcp", "tool_policy_ux"],
    "transfer_details": ["close_ux", "transfer_queue", "transfers"],
    "transfers": ["close_ux", "inband", "sftp_ux", "transfer_queue", "transfers"],
    "update": ["updates_startup"],
}
# The application logic that draws nothing. Its modules keep the names they had in src/app,
# so a change to one of them selects the window tests of the same feature.
MODEL = "crates/app-model"
# Reads the sources of every view and of MODEL, so any change there can fail it.
GUARD = "app::theme::guard::"


class ScopeError(Exception):
    """The affected crates cannot be determined."""


@dataclass
class Package:
    name: str
    directory: str  # relative to the workspace, "" for the application
    dependencies: set[str] = field(default_factory=set)
    dev_dependencies: set[str] = field(default_factory=set)


@dataclass
class Scope:
    full: bool = False
    # Every selected crate and why; the application's tests may be narrowed.
    packages: dict[str, str] = field(default_factory=dict)
    application: str | None = None
    filters: list[str] | None = None
    scripts: list[str] = field(default_factory=list)
    reasons: list[tuple[str, str]] = field(default_factory=list)


def output(command: list[str], cwd: Path) -> str:
    try:
        done = subprocess.run(command, cwd=cwd, capture_output=True, encoding="utf-8",
                              errors="surrogateescape")
    except OSError as error:
        raise ScopeError(f"{command[0]}: {error}") from error
    if done.returncode:
        raise ScopeError(f"{' '.join(command[:3])}: {done.stderr.strip()}")
    return done.stdout


def changed_files(root: Path, base: str) -> list[str]:
    commit = output(["git", "rev-parse", "--verify", "--end-of-options", base + "^{commit}"], root).strip()
    start = output(["git", "merge-base", commit, "HEAD"], root).strip()
    # Without rename detection a moved file is reported at both of its places.
    differing = output(["git", "diff", "--name-only", "--no-renames", "--no-relative", "-z", start, "--"], root)
    untracked = output(["git", "ls-files", "--others", "--exclude-standard", "-z"], root)
    return sorted({name for name in (differing + untracked).split("\0") if name})


def workspace(root: Path) -> dict[str, Package]:
    """The members by name, with the dependencies between them."""
    metadata = json.loads(output(["cargo", "metadata", "--format-version", "1", "--no-deps"], root))
    base = Path(metadata["workspace_root"]).resolve()
    packages: dict[str, Package] = {}
    by_directory: dict[Path, str] = {}
    for entry in metadata["packages"]:
        directory = Path(entry["manifest_path"]).resolve().parent
        relative = directory.relative_to(base).as_posix()
        packages[entry["name"]] = Package(entry["name"], "" if relative == "." else relative)
        by_directory[directory] = entry["name"]
    for entry in metadata["packages"]:
        package = packages[entry["name"]]
        for dependency in entry["dependencies"]:
            # Conditional dependencies count on every platform.
            path = dependency.get("path")
            name = by_directory.get(Path(path).resolve()) if path else None
            if name and name != package.name:
                kind = package.dev_dependencies if dependency["kind"] == "dev" else package.dependencies
                kind.add(name)
    return packages


def owner(path: str, packages: dict[str, Package]) -> Package | None:
    """The member whose directory holds the file; the application owns src/, tests/ and build.rs."""
    owners = [package for package in packages.values()
              if package.directory and path.startswith(package.directory + "/")]
    if owners:
        return max(owners, key=lambda package: len(package.directory))
    if path == "build.rs" or path.startswith(("src/", "tests/")):
        return next((package for package in packages.values() if not package.directory), None)
    return None


def counter():
    """scripts/check-tests.py, which reads Rust source without comments and strings."""
    if "check_tests" not in sys.modules:
        spec = importlib.util.spec_from_file_location("check_tests", Path(__file__).with_name("check-tests.py"))
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        sys.modules["check_tests"] = module
    return sys.modules["check_tests"]


def has_window_tests(name: str, root: Path) -> bool:
    """Whether the filter app::tests::<name>:: is sure to run a test on this machine."""
    parent, file = root / "src/app/tests.rs", root / "src/app/tests" / f"{name}.rs"
    if not parent.is_file() or not file.is_file():
        return False
    check = counter()
    declarations = check.strip(parent.read_text(encoding="utf-8"))
    declared = re.search(rf"(?:^|[;}}])\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+{re.escape(name)}\s*;", declarations)
    source = file.read_text(encoding="utf-8")
    # A module or test that only some platforms compile proves nothing about this one. The
    # tests inside an inline module with a condition are not told apart from the others.
    conditional = r"#!\s*\[\s*cfg\b|#\s*\[\s*cfg(?:_attr)?\b[^;{}]*?\bmod\s+\w+\s*\{"
    if not declared or re.search(conditional, check.strip(source)):
        return False
    try:
        tests, ignored = check.count(source)
    except check.CountError:
        return False
    gated = len(re.findall(r"#\s*\[\s*cfg(?:_attr)?\b", check.strip(source)))
    return tests - ignored - gated > 0


def dependents(names: set[str], packages: dict[str, Package]) -> dict[str, str]:
    """The crates that can notice a change in these, each with the dependency it has."""
    found: dict[str, str] = {}
    waiting = sorted(names)
    while waiting:
        name = waiting.pop(0)
        for package in packages.values():
            if name in package.dependencies and package.name not in names | found.keys():
                found[package.name] = f"depends on {name}"
                waiting.append(package.name)
    # A dev-dependency reaches the tests of a crate, but not the crates above it.
    changed = names | found.keys()
    for package in packages.values():
        used = sorted(package.dev_dependencies & changed)
        if used and package.name not in changed:
            found[package.name] = f"its tests use {used[0]}"
    return found


def mentions(path: str, root: Path, packages: dict[str, Package], cache: dict[str, str]) -> set[str]:
    """The crates whose Rust sources name a file that belongs to no crate, or its directory."""
    if not cache:
        for name in output(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
                            "*.rs"], root).split("\0"):
            if name and owner(name, packages) and (root / name).is_file():
                cache[name] = (root / name).read_text(encoding="utf-8", errors="replace")
    file = PurePosixPath(path)
    # A top directory is named for many reasons, so only a deeper one counts.
    wanted = [file.name] + ([f"{file.parent}/"] if len(file.parts) > 2 else [])
    return {owner(name, packages).name for name, text in cache.items()
            if any(part in text for part in wanted)}


def application_filters(path: str, root: Path) -> list[str] | None:
    """The test modules for a file of the application, or None for all of them."""
    parts = PurePosixPath(path).parts
    model = PurePosixPath(MODEL, "src").parts
    if not path.endswith(".rs") or parts[:2] != ("src", "app") and parts[:len(model)] != model:
        return None
    in_model = parts[:len(model)] == model
    below = parts[len(model):] if in_model else parts[2:]
    if not in_model and below[0] == "tests" and len(below) == 2:
        name = below[1][:-3]
        return [f"app::tests::{name}::"] if has_window_tests(name, root) else None
    if below[0] == "view" and len(below) > 1:
        below = below[1:]
    feature = below[0].removesuffix(".rs")
    modules = FEATURES.get(feature)
    if modules is None or not all(has_window_tests(name, root) for name in modules):
        return None
    # The first two hold the tests inside the feature's own files and may match none.
    return [f"app::{feature}::", f"app::view::{feature}::", *(f"app::tests::{name}::" for name in modules)]


def scope_of(files: list[str], root: Path, packages: dict[str, Package]) -> Scope:
    scope = Scope()
    application = next((package.name for package in packages.values() if not package.directory), None)
    scope.application = application
    changed: set[str] = set()  # crates that others may notice
    alone: set[str] = set()  # crates of which only a test or an example changed
    filters: set[str] | None = set()
    sources: dict[str, str] = {}

    for path in files:
        file = PurePosixPath(path)
        package = owner(path, packages)
        if file.name in FULL_NAMES or file.parts[0] in FULL_DIRECTORIES:
            scope.full = True
            reason = "the whole workspace: it can change every build"
        elif package and package.directory:
            inside = file.relative_to(package.directory).parts
            own = len(inside) > 1 and inside[0] in OWN_DIRECTORIES
            (alone if own else changed).add(package.name)
            reason = package.name + (", only its own tests" if own else "")
            if package.directory == MODEL and not own:
                selected = application_filters(path, root)
                filters = None if selected is None or filters is None else filters | set(selected)
        elif package:
            changed.add(package.name)
            selected = application_filters(path, root)
            if selected is None or filters is None:
                filters = None
            else:
                filters.update(selected)
            reason = f"{package.name}, " + ("all tests" if selected is None else "tests of the feature")
        elif file.suffix == ".rs":
            scope.full = True
            reason = "the whole workspace: no crate owns this source"
        elif file.parts[0] == "docs" or path in UNTESTED_NAMES or file.suffix == ".md":
            reason = "nothing to test"
        elif file.parts[0] == "scripts" and file.suffix == ".py":
            script = root / path
            has_test = script.is_file() and '"--self-test"' in script.read_text(encoding="utf-8")
            if has_test:
                scope.scripts.append(path)
            reason = "its self-test" if has_test else "nothing to test"
        elif names := mentions(path, root, packages, sources):
            changed |= names
            # Such a file belongs to no feature, also when only the logic of MODEL names it.
            if any(name == application or packages[name].directory == MODEL for name in names):
                filters = None
            reason = "named in " + ", ".join(sorted(names))
        else:
            scope.full = True
            reason = "the whole workspace: no crate can be named for it"
        scope.reasons.append((path, reason))

    if scope.full:
        scope.packages = {name: "whole workspace" for name in packages}
        return scope
    scope.packages = {name: "changed" for name in changed | alone}
    alone_only = alone - changed - dependents(changed, packages).keys()
    for name, reason in dependents(changed, packages).items():
        scope.packages.setdefault(name, reason)
    # The files of MODEL named their features above, unless a crate below it changed as well.
    model = {name for name in changed if packages[name].directory == MODEL}
    model -= dependents(changed - model, packages).keys()
    if application and scope.packages.keys() & (packages[application].dependencies
                                                | packages[application].dev_dependencies) - alone_only - model:
        # A change below the application can reach any of its features.
        filters = None
    if application in scope.packages and filters:
        scope.filters = sorted(filters | {GUARD})
    return scope


def plan(scope: Scope, count: bool) -> list[list[str]]:
    """The commands in the order they run: the cheap ones first."""
    python = [sys.executable]
    commands = [[*python, script, "--self-test"] for script in scope.scripts]
    if count:
        commands.append([*python, "scripts/check-tests.py"])
    if scope.full:
        selection = ["--workspace", "--all-features"]
        return [*commands, ["cargo", "check", "--all-targets", *selection], ["cargo", "test", *selection]]
    names = sorted(scope.packages)
    if names:
        commands.append(["cargo", "check", "--all-targets", "--all-features",
                         *(part for name in names for part in ("-p", name))])
    if scope.filters:
        # The filter would also narrow the other crates, so they get a command of their own.
        names.remove(scope.application)
    if names:
        commands.append(["cargo", "test", "--all-features", *(part for name in names for part in ("-p", name))])
    if scope.filters:
        commands.append(["cargo", "test", "--all-features", "-p", scope.application, "--", *scope.filters])
    return commands


def show(scope: Scope, packages: dict[str, Package], commands: list[list[str]]) -> None:
    print(f"changed files ({len(scope.reasons)}):")
    for path, reason in scope.reasons[:60]:
        print(f"  {os.fsencode(path).decode('utf-8', 'replace')}  -> {reason}")
    if len(scope.reasons) > 60:
        print(f"  ... and {len(scope.reasons) - 60} more")
    if scope.full:
        print(f"\nscope: the whole workspace ({len(packages)} crates)")
    else:
        print(f"\nscope: {len(scope.packages)} of {len(packages)} crates")
        for name, reason in sorted(scope.packages.items()):
            print(f"  {name}  ({reason})")
        if scope.filters:
            print(f"  {scope.application} runs only: " + " ".join(scope.filters))
        skipped = sorted(packages.keys() - scope.packages.keys())
        if skipped:
            print("not tested: " + ", ".join(skipped))
    print("\ncommands:" if commands else "\nnothing to run")
    for command in commands:
        print("  " + shlex.join(command))
    sys.stdout.flush()


def run(root: Path, base: str, everything: bool, dry_run: bool) -> int:
    try:
        packages = workspace(root)
        files = changed_files(root, base)
        if everything:
            scope = Scope(full=True, reasons=[(path, "the whole workspace: --all") for path in files])
        else:
            scope = scope_of(files, root, packages)
    except (ScopeError, OSError, ValueError, KeyError) as error:
        print(f"test-changed: {error}\ntest-changed: use --all to test everything", file=sys.stderr)
        return 2
    count = scope.full or any(path.endswith(".rs") for path in files)
    commands = plan(scope, count and (root / "scripts/check-tests.py").is_file())
    show(scope, packages, commands)
    if not files and base == "HEAD" and not everything:
        print("nothing is uncommitted; --base main tests the commits of this branch")
    if dry_run:
        return 0
    for command in commands:
        print("\n== " + shlex.join(command), flush=True)
        code = subprocess.run(command, cwd=root).returncode
        if code:
            print(f"\ntest-changed: failed with exit code {code}: {shlex.join(command)}", file=sys.stderr)
            return code if code > 0 else 1
    if commands and not scope.full:
        print("\ntest-changed: the selected tests passed; the whole suite runs in CI")
    return 0


def self_test() -> int:
    failures: list[str] = []

    def expect(what: str, condition: bool) -> None:
        if not condition:
            failures.append(what)

    repository = Path(__file__).resolve().parent.parent
    for feature, modules in FEATURES.items():
        for name in modules:
            expect(f"FEATURES[{feature!r}]: src/app/tests/{name}.rs is not declared or has no test",
                   has_window_tests(name, repository))
        expect(f"FEATURES[{feature!r}] names no source file", any(
            (repository / directory / f"{feature}{suffix}").exists()
            for directory in ["src/app", "src/app/view", f"{MODEL}/src"] for suffix in [".rs", ""]))
    theme = repository / "src/app/theme.rs"
    guard = re.search(r"^mod guard \{.*?^\}", theme.read_text("utf-8"), re.M | re.S) if theme.is_file() else None
    expect(f"{GUARD} does not exist or has no test", guard is not None and counter().count(guard.group())[0] > 0)

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw).resolve()

        def write(name: str, text: str = "") -> None:
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text, encoding="utf-8")

        def git(*arguments: str) -> None:
            output(["git", "-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false",
                    "-c", "core.hooksPath=/dev/null", *arguments], root)

        def crate(name: str, dependencies: str = "") -> str:
            return f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n{dependencies}'

        # app -> model -> core; app -> wire; tests of store use wire; alone stands alone.
        members = {
            "model": '[dependencies]\ncore-x = { path = "../core" }\n',
            "core": "",
            "wire": "",
            "store": '[dev-dependencies]\nwire-x = { path = "../wire" }\n',
            "above": '[target.\'cfg(windows)\'.dependencies]\nstore-x = { path = "../store" }\n',
            "alone": "",
            "app-model": '[dependencies]\nunder-x = { path = "../under" }\n',
            "under": "",
        }
        write("Cargo.toml", crate("app-x", '[dependencies]\nmodel-x = { path = "crates/model" }\n'
                                           'app-model-x = { path = "crates/app-model" }\n'
                                           'wire-x = { path = "crates/wire" }\n[workspace]\nmembers = ["crates/*"]\n'))
        write("src/main.rs", "mod app;\nfn main() {}\n")
        for name, dependencies in members.items():
            write(f"crates/{name}/Cargo.toml", crate(f"{name}-x", dependencies))
            write(f"crates/{name}/src/lib.rs")
        write("crates/wire/src/lib.rs", '// starts scripts/server.sh\n')
        write("crates/app-model/src/lib.rs", '// reads assets/model/list.txt\n')
        write("crates/alone/src/lib.rs", '// reads assets/alone/a.txt\n')
        write("crates/core/tests/flow.rs")
        for name in ["mod", "theme", "batch", "view/batch/editor"]:
            write(f"src/app/{name}.rs")
        test = "#[test]\nfn works() {}\n"
        write("src/app/tests.rs", "mod batch;\nmod hosts;\n// mod undeclared;\nmod empty;\nmod ignored;\n"
                                  "#[cfg(windows)]\nmod gated;\nmod partly;\nmod inline;\n")
        for name in ["batch", "hosts", "undeclared", "gated"]:
            write(f"src/app/tests/{name}.rs", test)
        write("src/app/tests/empty.rs", "// #[test]\nfn helper() {}\n")
        write("src/app/tests/ignored.rs", "#[ignore]\n" + test)
        write("src/app/tests/partly.rs", "#[cfg(windows)]\n" + test)
        write("src/app/tests/inline.rs", "#[cfg(windows)]\n#[allow(unused)]\npub(super) mod only {\n" + test * 3 + "}\n")
        write("tests/whole.rs", test)
        write("build.rs", 'fn main() { println!("cargo:rerun-if-changed=assets/icons/a.ico"); }\n')
        for name in ["vendor/x/src/lib.rs", ".github/workflows/ci.yml", ".gitignore",
                     "docs/a.md", "README.md", "scripts/server.sh", "assets/icons/b.svg",
                     "assets/model/list.txt", "tool/make.py"]:
            write(name)
        write("scripts/tool.py", 'add_argument("--self-test")')
        git("init", "-q", "-b", "main")
        git("add", "-A")
        git("commit", "-qm", "first")

        packages = workspace(root)
        everything = set(packages)
        expect("metadata names every member", len(packages) == 9)

        batch = ["app::batch::", "app::tests::batch::", GUARD, "app::view::batch::"]
        # changed files, expected crates, expected filters of the application, scripts
        cases = [
            ("nothing", [], set(), None, []),
            ("a crate nothing depends on", ["crates/alone/src/lib.rs"], {"alone-x"}, None, []),
            ("a crate and all above it", ["crates/core/src/lib.rs"], {"core-x", "model-x", "app-x"}, None, []),
            ("a dev-dependency stops at the tests", ["crates/wire/src/lib.rs"], {"wire-x", "store-x", "app-x"}, None, []),
            ("a dependency of another platform", ["crates/store/src/lib.rs"], {"store-x", "above-x"}, None, []),
            ("an integration test", ["crates/core/tests/flow.rs"], {"core-x"}, None, []),
            ("another file of a crate", ["crates/core/README.md"], {"core-x", "model-x", "app-x"}, None, []),
            ("a feature of the application", ["src/app/view/batch/editor.rs"], {"app-x"}, batch, []),
            ("logic of a feature", ["crates/app-model/src/batch/plan.rs"], {"app-model-x", "app-x"}, batch, []),
            ("shared logic", ["crates/app-model/src/copy.rs"], {"app-model-x", "app-x"}, None, []),
            ("logic of a feature and shared logic", ["crates/app-model/src/batch.rs", "crates/app-model/src/copy.rs"],
             {"app-model-x", "app-x"}, None, []),
            ("logic of a feature and a crate below", ["crates/app-model/src/batch.rs", "crates/under/src/lib.rs"],
             {"app-model-x", "under-x", "app-x"}, None, []),
            ("a window test", ["src/app/tests/hosts.rs"], {"app-x"}, ["app::tests::hosts::", GUARD], []),
            ("an integration test of the application", ["src/app/batch.rs", "tests/whole.rs"], {"app-x"}, None, []),
            *((f"a window test that would run nothing: {name}", [f"src/app/tests/{name}.rs"], {"app-x"}, None, [])
              for name in ["undeclared", "empty", "ignored", "gated", "partly", "inline"]),
            ("a window test, and one that would run nothing", ["src/app/tests/hosts.rs", "src/app/tests/empty.rs"],
             {"app-x"}, None, []),
            ("two features", ["src/app/batch.rs", "src/app/tests/hosts.rs"], {"app-x"},
             sorted([*batch, "app::tests::hosts::"]), []),
            ("a shared file of the application", ["src/app/batch.rs", "src/app/theme.rs"], {"app-x"}, None, []),
            ("a shared file first", ["src/app/theme.rs", "src/app/tests/hosts.rs"], {"app-x"}, None, []),
            ("the helpers of the window tests", ["src/app/tests.rs"], {"app-x"}, None, []),
            ("a removed window test", ["src/app/tests/gone.rs"], {"app-x"}, None, []),
            ("a feature whose test module is gone", ["src/app/view/home.rs"], {"app-x"}, None, []),
            ("the entry point", ["src/main.rs"], {"app-x"}, None, []),
            ("the build script", ["build.rs"], {"app-x"}, None, []),
            ("a feature and a crate below", ["src/app/batch.rs", "crates/model/src/lib.rs"], {"app-x", "model-x"}, None, []),
            ("a feature and an integration test below", ["src/app/batch.rs", "crates/wire/tests/a.rs"],
             {"app-x", "wire-x"}, batch, []),
            ("a feature and a crate beside", ["src/app/batch.rs", "crates/alone/src/lib.rs"], {"app-x", "alone-x"}, batch, []),
            ("documents", ["docs/a.md", "README.md", ".gitignore"], set(), None, []),
            ("a script with a self-test", ["scripts/tool.py"], set(), None, ["scripts/tool.py"]),
            ("a removed script", ["scripts/gone.py"], set(), None, []),
            ("a file a crate names", ["scripts/server.sh"], {"wire-x", "store-x", "app-x"}, None, []),
            ("a file in a directory a crate names", ["assets/icons/b.svg"], {"app-x"}, None, []),
            ("a feature and a file the shared logic names", ["src/app/batch.rs", "assets/model/list.txt"],
             {"app-model-x", "app-x"}, None, []),
            ("a feature and a file a crate beside names", ["src/app/batch.rs", "assets/alone/a.txt"],
             {"alone-x", "app-x"}, batch, []),
        ]
        for name, files, expected, filters, scripts in cases:
            scope = scope_of(files, root, packages)
            found = (scope.full, set(scope.packages), scope.filters, scope.scripts)
            wanted = (False, expected, filters, scripts)
            expect(f"{name}: expected {wanted}, got {found}", found == wanted)
        for path in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml", "vendor/x/src/lib.rs",
                     "vendor/README.md", ".github/workflows/ci.yml", "crates/core/Cargo.toml",
                     "crates/removed/src/lib.rs", "tool/make.py", "unknown.bin", "tool/lib.rs", "docs/lib.rs"]:
            scope = scope_of(["crates/alone/src/lib.rs", path], root, packages)
            expect(f"{path} selects the whole workspace", scope.full and set(scope.packages) == everything)

        # A feature is not narrowed to a window test module that lost its tests.
        write("src/app/tests/batch.rs", "fn helper() {}\n")
        expect("a feature whose window tests are gone runs every test",
               scope_of(["src/app/batch.rs"], root, packages).filters is None)
        write("src/app/tests/batch.rs", test)

        commands = plan(scope_of(["src/app/batch.rs", "crates/alone/src/lib.rs"], root, packages), False)
        expect("a check comes before the tests, and a filter reaches only the application", commands == [
            ["cargo", "check", "--all-targets", "--all-features", "-p", "alone-x", "-p", "app-x"],
            ["cargo", "test", "--all-features", "-p", "alone-x"],
            ["cargo", "test", "--all-features", "-p", "app-x", "--", *batch]])
        commands = plan(scope_of(["Cargo.lock"], root, packages), True)
        expect("the whole workspace is checked and tested", [command[1:] for command in commands] == [
            ["scripts/check-tests.py"], ["check", "--all-targets", "--workspace", "--all-features"],
            ["test", "--workspace", "--all-features"]])

        # What Git reports: committed on the branch, staged, unstaged, untracked, moved.
        expect("a clean tree has no changes", changed_files(root, "HEAD") == [])
        git("checkout", "-q", "-b", "work")
        write("crates/core/src/lib.rs", "// committed\n")
        git("commit", "-qam", "second")
        git("checkout", "-q", "main")
        write("docs/a.md", "only on main\n")
        git("commit", "-qam", "third")
        git("checkout", "-q", "work")
        write("crates/wire/src/lib.rs", "// staged\n")
        git("add", "-A")
        write("crates/model/src/lib.rs", "// unstaged\n")
        write("crates/alone/src/a 新 file.rs")
        (root / "README.md").unlink()
        git("mv", "crates/store/src/lib.rs", "crates/store/src/moved.rs")
        uncommitted = sorted(["README.md", "crates/alone/src/a 新 file.rs", "crates/model/src/lib.rs",
                              "crates/store/src/lib.rs", "crates/store/src/moved.rs", "crates/wire/src/lib.rs"])
        found = changed_files(root, "HEAD")
        expect(f"every kind of uncommitted change is found: {found}", found == uncommitted)
        found = changed_files(root, "main")
        expect(f"a base adds the commits of the branch, not those of the base: {found}",
               found == sorted([*uncommitted, "crates/core/src/lib.rs"]))
        try:
            changed_files(root, "no-such-branch")
            expect("an unknown base is an error", False)
        except ScopeError:
            pass

    for failure in failures:
        print("self-test: " + failure, file=sys.stderr)
    print(f"self-test: {'FAILED' if failures else 'passed'}")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Check and test the crates a change affects.")
    parser.add_argument("--base", default="HEAD", metavar="REVISION",
                        help="compare with the point where this branch left REVISION (default: HEAD, "
                             "the uncommitted changes)")
    parser.add_argument("--dry-run", action="store_true", help="show the scope and the commands, run nothing")
    parser.add_argument("--all", action="store_true", help="the whole workspace, whatever changed")
    parser.add_argument("--self-test", action="store_true", help="check the selection rules and exit")
    arguments = parser.parse_args()
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    try:
        if arguments.self_test:
            return self_test()
        return run(Path(__file__).resolve().parent.parent, arguments.base, arguments.all, arguments.dry_run)
    except KeyboardInterrupt:
        print("test-changed: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
