#!/usr/bin/env python3
"""Measure how long checking, testing and building a commit takes.

Four items, each timed --runs times:

    window   change one line of the main window, then check the workspace
    logic    change one line of the application logic, then run that module's tests
    full     change one line of the main window, then run every test
    clean    build the workspace into an empty target directory

Every commit is measured in a detached worktree with target directories of its own, all in
one temporary directory that is removed at the end, also after Ctrl+C. The working copy is
not measured and not touched. Cargo runs with --locked --offline: when a dependency is
missing the script stops instead of downloading into the user's cache. The user's Cargo
configuration is read, as always, but never written; the parts that affect build times are
recorded, because two reports are only comparable when they agree.

The "one line" is a probe appended to the file. The dependencies and the probe itself are
built before the clock starts, and each run changes only the value in its body, so rustc
has to check, compile and link a changed function every time.

Nothing is compiled, for preparation or for a timed run, until the 1-minute load is at
most half the cores. When that does not happen within --max-wait minutes the script gives
up, removes what it created and exits with 3. A command that takes longer than
--max-command minutes is ended. When other processes used more than that many cores during
a run, the run is recorded as invalid, and so is a test run in which no test ran. A median
is given only when every run is valid.

Usage:

    python3 scripts/measure-build.py 6d6c5f1e
    python3 scripts/measure-build.py 6d6c5f1e HEAD --items window logic
    python3 scripts/measure-build.py --self-test

The report is rewritten after every run, by default in target/measure-build/. Exit code: 0
when every item has a median, 1 when one has not, 2 when a commit cannot be measured, 3
when the machine stayed busy, 130 after an interrupt.
macOS and Linux only.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from pathlib import Path

ITEMS = {
    "window": "one main window line, then check",
    "logic": "one application logic line, then its tests",
    "full": "one main window line, then every test",
    "clean": "build without a cache",
}
# The first file that exists is changed, so commits before and after the split of the
# application (docs, ADR-5) are measured with the same edit.
WINDOW_FILES = ["src/app/view.rs"]
LOGIC_FILES = ["crates/app-model/src/transfers.rs", "src/app/transfers.rs"]
PROBE = "\n#[used]\nstatic MEASURE_BUILD_PROBE: fn() -> u32 = || {value};\n"
SAMPLE_SECONDS = 5


class MeasureError(Exception):
    """The commit cannot be measured."""


class BusyError(Exception):
    """The machine did not become idle in time."""


def log(message: str) -> None:
    print(f"[{datetime.datetime.now():%H:%M:%S}] {message}", flush=True)


def git(repo: Path, *arguments: str) -> str:
    done = subprocess.run(["git", "-C", str(repo), *arguments], capture_output=True, text=True)
    if done.returncode:
        raise MeasureError(f"git {arguments[0]}: {done.stderr.strip()}")
    return done.stdout.strip()


def processes() -> dict[int, tuple[int, str]]:
    """The parent and the start time of every process."""
    done = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,lstart="], capture_output=True, text=True,
                          env={**os.environ, "LC_ALL": "C"})
    rows = (line.split(None, 2) for line in done.stdout.splitlines())
    return {int(pid): (int(parent), started.strip()) for pid, parent, started in rows}


def descendants(root: int) -> dict[int, str]:
    """The processes started below root, in whatever session, with their start times."""
    table = processes()
    found: dict[int, str] = {}
    waiting = [root]
    while waiting:
        parent = waiting.pop()
        for pid, (its_parent, started) in table.items():
            if its_parent == parent and pid not in found:
                found[pid] = started
                waiting.append(pid)
    return found


def other_cpu() -> float | None:
    """The cores used by processes this script did not start."""
    done = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,pcpu="], capture_output=True, text=True,
                          env={**os.environ, "LC_ALL": "C"})
    if done.returncode:
        return None
    processes = {}
    for line in done.stdout.splitlines():
        pid, parent, cpu = line.split()
        processes[int(pid)] = (int(parent), float(cpu))
    total = 0.0
    for pid, (_, cpu) in processes.items():
        seen = set()
        while pid in processes and pid not in seen and pid != os.getpid():
            seen.add(pid)
            pid = processes[pid][0]
        if pid != os.getpid():
            total += cpu
    return total / 100


class Sampler(threading.Thread):
    """Records the load and the CPU use of others while a command runs."""

    def __init__(self) -> None:
        super().__init__(daemon=True)
        self.done = threading.Event()
        self.loads: list[float] = []
        self.others: list[float] = []

    def run(self) -> None:
        while not self.done.wait(SAMPLE_SECONDS):
            self.loads.append(os.getloadavg()[0])
            cpu = other_cpu()
            if cpu is not None:
                self.others.append(cpu)

    def stop(self) -> None:
        self.done.set()
        self.join()


def terminate(process: subprocess.Popen) -> None:
    """End a command, its process group, and its descendants that left the group.

    The shells a terminal test starts have a session of their own. They are found through
    their parents, so they are collected before a parent is ended; the start time keeps a
    process that got a reused number out of it.
    """
    detached: dict[int, str] = {}
    for number in (signal.SIGTERM, signal.SIGKILL):
        detached |= descendants(process.pid)
        for pid in list(detached):
            detached |= descendants(pid)
        try:
            os.killpg(process.pid, number)
        except (ProcessLookupError, PermissionError):
            # macOS answers EPERM, not ESRCH, when the group holds only ended processes.
            pass
        table = processes()
        for pid, started in detached.items():
            if table.get(pid, (0, ""))[1] == started:
                try:
                    os.kill(pid, number)
                except (ProcessLookupError, PermissionError):
                    pass
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass


def execute(command: list[str], cwd: Path, env: dict[str, str], output: Path,
            max_minutes: float) -> tuple[int, float]:
    """Run a command in a process group of its own, so an interrupt can end all of it."""
    with output.open("wb") as sink:
        started = time.monotonic()
        process = subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                   stdout=sink, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            code = process.wait(timeout=max_minutes * 60)
            return code, time.monotonic() - started
        except subprocess.TimeoutExpired:
            terminate(process)
            raise MeasureError(f"{' '.join(command)} took longer than {max_minutes:g} minutes") from None
        except BaseException:
            terminate(process)
            raise


def wait_until_idle(max_load: float, max_wait: float) -> float:
    """Wait for a quiet machine, using no CPU meanwhile; returns the seconds waited."""
    started = time.monotonic()
    announced = 0.0
    while True:
        load = os.getloadavg()[0]
        waited = time.monotonic() - started
        if load <= max_load:
            return waited
        if waited >= max_wait * 60:
            raise BusyError(f"load {load:.1f} is still above {max_load:.1f} after "
                            f"{max_wait:g} minutes; measure when the machine is idle")
        if waited >= announced:
            log(f"load {load:.1f} is above {max_load:.1f}, waiting")
            announced += 60
        time.sleep(min(SAMPLE_SECONDS, max(0.1, max_wait * 60 - waited)))


def cargo_settings() -> dict:
    """The user's settings that change build times. Nothing else is copied: the file may
    hold registry tokens."""
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    for name in ("config.toml", "config"):
        path = home / name
        if path.is_file():
            config = tomllib.loads(path.read_text(encoding="utf-8"))
            build = {key: value for key, value in config.get("build", {}).items()
                     if key in ("incremental", "rustflags", "target", "rustc-wrapper")}
            return {"build": build, "profile": config.get("profile", {})}
    return {}


def module_filter(file: Path) -> list[str]:
    """The test filter for a file below src/: its module, or nothing for a crate root."""
    parts = list(file.with_suffix("").parts)
    if parts[-1] == "mod" or parts in (["lib"], ["main"]):
        parts.pop()
    return ["::".join(parts) + "::"] if parts else []


class Commit:
    """One commit in its own worktree and target directories."""

    def __init__(self, repo: Path, sha: str, area: Path, options: argparse.Namespace) -> None:
        self.options = options
        self.area = area
        self.tree = area / "source"
        self.target = area / "target"
        self.output = area / "output.log"
        self.originals: dict[Path, str] = {}
        # No hook of the repository may run for a measurement.
        git(repo, "-c", "core.hooksPath=/dev/null", "worktree", "add", "--detach", str(self.tree), sha)
        self.env = {
            **os.environ,
            "CARGO_BUILD_JOBS": str(options.jobs),
            "RUST_TEST_THREADS": str(options.test_threads),
            "CARGO_TERM_COLOR": "never",
            # A compiler cache would make the build without a cache meaningless.
            "RUSTC_WRAPPER": "",
            "RUSTC_WORKSPACE_WRAPPER": "",
            "RUSTUP_AUTO_INSTALL": "0",
        }

    def cargo(self, arguments: list[str], target: Path) -> tuple[int, float]:
        env = {**self.env, "CARGO_TARGET_DIR": str(target)}
        return execute(["cargo", *arguments], self.tree, env, self.output, self.options.max_command)

    def tail(self) -> str:
        return "\n".join(self.output.read_text(errors="replace").splitlines()[-20:])

    def source(self, override: str | None, candidates: list[str]) -> Path:
        names = [override] if override else candidates
        for name in names:
            if (self.tree / name).is_file():
                return self.tree / name
        raise MeasureError(f"none of {', '.join(names)} exists in this commit")

    def probe(self, file: Path, value: int) -> None:
        original = self.originals.setdefault(file, file.read_text(encoding="utf-8"))
        file.write_text(original + PROBE.replace("{value}", str(value)), encoding="utf-8")

    def restore(self) -> None:
        for file, original in self.originals.items():
            file.write_text(original, encoding="utf-8")
        self.originals.clear()

    def plan(self, item: str) -> tuple[Path | None, list[str], list[str]]:
        """The file to change, the untimed preparation and the timed command."""
        locked = ["--locked", "--offline"]
        if item == "window":
            command = ["check", "--workspace", "--all-targets", "--all-features", *locked]
            return self.source(self.options.window_file, WINDOW_FILES), command, command
        if item == "full":
            command = ["test", "--workspace", "--all-features", *locked]
            # Every test program runs, so a failing test does not shorten the time.
            return (self.source(self.options.window_file, WINDOW_FILES), [*command, "--no-run"],
                    [*command, "--no-fail-fast"])
        if item == "logic":
            file = self.source(self.options.logic_file, LOGIC_FILES)
            package = next(parent for parent in file.parents if (parent / "Cargo.toml").is_file())
            manifest = tomllib.loads((package / "Cargo.toml").read_text(encoding="utf-8"))
            name = manifest["package"]["name"]
            library = (package / "src/lib.rs").is_file()
            command = ["test", "-p", name, *(["--lib"] if library else ["--bin", name]),
                       "--all-features", *locked]
            return file, [*command, "--no-run"], [*command, *module_filter(file.relative_to(package / "src"))]
        return None, [], ["build", "--workspace", *locked]

    def measure(self, item: str, result: dict, save) -> None:
        self.restore()
        file, prepare, command = self.plan(item)
        result["command"] = "cargo " + " ".join(command)
        result["changed_file"] = str(file.relative_to(self.tree)) if file else None
        target = self.target if file else self.area / "clean"
        if file:
            wait_until_idle(self.options.max_load, self.options.max_wait)
            log(f"{item}: preparing")
            self.probe(file, 0)
            code, _ = self.cargo(prepare, target)
            if code:
                result["error"] = "the preparation failed:\n" + self.tail()
                return
        for index in range(1, self.options.runs + 1):
            if file:
                self.probe(file, index)
            else:
                shutil.rmtree(target, ignore_errors=True)
            run = self.timed(command, target)
            result["runs"].append(run)
            save()
            log(f"{item} {index}/{self.options.runs}: {run['seconds']:.1f} s"
                + ("" if run["valid"] else "  INVALID: " + "; ".join(run["problems"])))
            if "output" in run:
                break
        if not file:
            shutil.rmtree(target, ignore_errors=True)

    def timed(self, command: list[str], target: Path) -> dict:
        limit = self.options.max_load
        waited = wait_until_idle(limit, self.options.max_wait)
        load = os.getloadavg()[0]
        sampler = Sampler()
        sampler.start()
        try:
            code, seconds = self.cargo(command, target)
        finally:
            sampler.stop()
        others = statistics.fmean(sampler.others) if sampler.others else None
        problems = []
        if others is not None and others > limit:
            problems.append(f"other processes used {others:.1f} cores")
        run = {
            "seconds": round(seconds, 2),
            "waited_seconds": round(waited, 1),
            "load_before": round(load, 2),
            "load_peak": round(max([load, *sampler.loads, os.getloadavg()[0]]), 2),
            "other_cores": None if others is None else round(others, 2),
            "exit_code": code,
        }
        output = self.output.read_text(errors="replace")
        if command[0] == "test":
            run["tests_run"] = sum(map(int, re.findall(r"^running (\d+) tests?$", output, re.M)))
            if not run["tests_run"]:
                problems.append("no test ran")
            run["tests_failed"] = sorted(set(re.findall(r"^test (.+) \.\.\. FAILED$", output, re.M)))
        # A failing test is reported, but its run took the full time. Anything else that
        # fails, such as a compiler error, did not do the work being timed.
        if code and not (run.get("tests_failed") and "could not compile" not in output):
            problems.append(f"cargo exited with {code}")
            run["output"] = self.tail()
        run["valid"] = not problems
        run["problems"] = problems
        return run


def remove(repo: Path, area: Path) -> None:
    """Remove the worktree and the directory this script created, and nothing else."""
    # A second Ctrl+C must not leave the worktree registered.
    previous = {number: signal.signal(number, signal.SIG_IGN) for number in INTERRUPTS}
    try:
        tree = area / "source"
        if tree.exists():
            try:
                git(repo, "worktree", "remove", "--force", str(tree))
            except MeasureError as error:
                log(f"{error}; run: git worktree remove --force {tree}")
        shutil.rmtree(area, ignore_errors=True)
        if area.exists():
            log(f"could not remove {area}")
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)


INTERRUPTS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


def interrupt(_number, _frame):
    # One is enough: a second one must not cut the cleanup short.
    for number in INTERRUPTS:
        signal.signal(number, signal.SIG_IGN)
    raise KeyboardInterrupt


def measure_commit(repo: Path, sha: str, options: argparse.Namespace, destination: Path) -> dict:
    report = {
        "commit": sha,
        "subject": git(repo, "log", "-1", "--format=%s", sha),
        "started": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        "machine": {"system": platform.platform(), "arch": platform.machine(), "cores": os.cpu_count()},
        "settings": {
            "jobs": options.jobs,
            "test_threads": options.test_threads,
            "max_load": options.max_load,
            "max_wait_minutes": options.max_wait,
            "max_command_minutes": options.max_command,
            "cargo_config": cargo_settings(),
            "environment": {key: value for key, value in os.environ.items()
                            if key in ("RUSTFLAGS", "CARGO_INCREMENTAL")
                            or key.startswith("CARGO_PROFILE_")},
        },
        "finished": False,
        "items": {item: {"description": ITEMS[item], "command": None, "changed_file": None,
                         "runs": [], "median_seconds": None} for item in options.items},
    }

    def save() -> None:
        partial = destination.with_suffix(".partial")
        partial.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        partial.replace(destination)

    wait_until_idle(options.max_load, options.max_wait)
    area = Path(tempfile.mkdtemp(prefix="shellune-measure-", dir=options.work_dir)).resolve()
    log(f"measuring {sha[:8]} in {area}")
    try:
        commit = Commit(repo, sha, area, options)
        code, _ = execute(["rustc", "-vV"], commit.tree, commit.env, commit.output, 1)
        if code:
            raise MeasureError("the commit's Rust toolchain is not available:\n" + commit.tail())
        version = commit.output.read_text()
        report["machine"]["rustc"] = version.splitlines()[0]
        # Only this platform's packages: the cache rarely holds those of the others.
        host = re.search(r"^host: (\S+)$", version, re.M).group(1)
        code, _ = commit.cargo(["fetch", "--locked", "--offline", "--target", host], commit.target)
        if code:
            raise MeasureError("a dependency is not in the Cargo cache; run cargo fetch --locked "
                               f"--target {host} in a checkout of the commit first:\n" + commit.tail())
        save()
        for item in options.items:
            result = report["items"][item]
            commit.measure(item, result, save)
            if "error" in result:
                log(f"{item}: {result['error']}")
            valid = [run["seconds"] for run in result["runs"] if run["valid"]]
            if len(valid) == options.runs:
                result["median_seconds"] = round(statistics.median(valid), 2)
            save()
        report["finished"] = True
        save()
    finally:
        remove(repo, area)
    return report


def show(report: dict, destination: Path) -> None:
    print(f"\n{report['commit'][:8]} {report['subject']}")
    print(f"jobs {report['settings']['jobs']}, test threads {report['settings']['test_threads']}\n")
    print("| item | runs (s) | median (s) | load before |")
    print("| --- | --- | --- | --- |")
    for item, result in report["items"].items():
        runs = result["runs"]
        times = ", ".join(f"{run['seconds']:.1f}" + ("" if run["valid"] else " invalid") for run in runs)
        median = result["median_seconds"]
        print(f"| {item} | {times or 'none'} | {'none' if median is None else f'{median:.1f}'} | "
              + ", ".join(f"{run['load_before']:.1f}" for run in runs) + " |")
    for item, result in report["items"].items():
        failed = sorted({name for run in result["runs"] for name in run.get("tests_failed", [])})
        if failed:
            print(f"\n{item}: failing tests: {', '.join(failed)}")
    print(f"\nreport: {destination}", flush=True)


def run(repo: Path, options: argparse.Namespace) -> int:
    # Every name is resolved first: a branch may move during the measurement.
    shas = [git(repo, "rev-parse", "--verify", "--end-of-options", name + "^{commit}")
            for name in options.commits]
    options.out.mkdir(parents=True, exist_ok=True)
    complete = True
    for sha in dict.fromkeys(shas):
        stamp = f"{datetime.datetime.now():%Y%m%d-%H%M%S}"
        destination = options.out / f"{stamp}-{sha[:8]}.json"
        report = measure_commit(repo, sha, options, destination)
        show(report, destination)
        complete &= all(item["median_seconds"] is not None for item in report["items"].values())
    return 0 if complete else 1


def self_test() -> int:
    """Measure a tiny workspace with the real Cargo, once per outcome."""
    failures = []

    def expect(what: str, condition: bool) -> None:
        if not condition:
            failures.append(what)

    for name, expected in [("app/transfers.rs", ["app::transfers::"]), ("transfers.rs", ["transfers::"]),
                           ("app/files/mod.rs", ["app::files::"]), ("lib.rs", []), ("main.rs", []),
                           ("app/lib.rs", ["app::lib::"])]:
        expect(f"the module of src/{name}", module_filter(Path(name)) == expected)

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw).resolve()
        repo, work, out = root / "repo", root / "work", root / "out"
        work.mkdir()
        test = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn works() {}\n}\n"
        package = '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n'

        def commit(files: dict[str, str]) -> str:
            for name, content in files.items():
                (repo / name).parent.mkdir(parents=True, exist_ok=True)
                (repo / name).write_text(content, encoding="utf-8")
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=repo, check=True, capture_output=True)
            git(repo, "add", "-A")
            git(repo, "-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false",
                "-c", "core.hooksPath=/dev/null", "commit", "-qm", "fixture")
            return git(repo, "rev-parse", "HEAD")

        repo.mkdir()
        git(repo, "init", "-q")
        before = commit({
            "Cargo.toml": package % "shellune" + '[workspace]\nmembers = ["crates/*"]\n',
            "crates/core/Cargo.toml": package % "core-fixture",
            "crates/core/src/lib.rs": "",
            "src/main.rs": "mod app { pub mod transfers; pub mod view; }\nfn main() {}\n",
            "src/app/view.rs": test,
            "src/app/transfers.rs": test,
        })
        (repo / "src/app/transfers.rs").unlink()
        after = commit({
            "crates/app-model/Cargo.toml": package % "shellune-app-model",
            "crates/app-model/src/lib.rs": "pub mod transfers;\n",
            "crates/app-model/src/transfers.rs": test,
            "src/main.rs": "mod app { pub mod view; }\nfn main() {}\n",
            "src/app/view.rs": test.replace("{}", "{ panic!() }"),
        })
        broken = commit({"src/app/view.rs": "fn broken( {\n"})
        (repo / "src/app/view.rs").write_text("uncommitted", encoding="utf-8")

        def measure(sha: str, *extra: str) -> tuple[int, dict]:
            options = parse([sha, "--runs", "2", "--jobs", "2", "--max-load", "100000", "--work-dir", str(work),
                             "--out", str(out / sha[:8]), *extra])
            code = run(repo, options)
            reports = sorted((out / sha[:8]).glob("*.json"))
            return code, json.loads(reports[-1].read_text(encoding="utf-8"))

        code, report = measure(before)
        items = report["items"]
        expect("a good commit exits with 0", code == 0)
        expect("the report names the commit", report["commit"] == before and report["finished"])
        expect("every item has its runs and a median", all(
            len(item["runs"]) == 2 and item["median_seconds"] for item in items.values()))
        expect("the logic item runs only that module", "app::transfers::" in items["logic"]["command"]
               and all(entry["tests_run"] == 1 for entry in items["logic"]["runs"]))
        expect("the full item runs every test", all(entry["tests_run"] == 2 for entry in items["full"]["runs"]))

        code, report = measure(after, "--items", "logic", "full")
        items = report["items"]
        expect("the logic item follows the module into its crate",
               items["logic"]["changed_file"] == LOGIC_FILES[0] and "--lib" in items["logic"]["command"])
        expect("a failing test is named and its time kept", code == 0 and all(
            entry["tests_failed"] and entry["valid"] for entry in items["full"]["runs"]))

        code, report = measure(after, "--items", "logic", "--logic-file", "crates/core/src/lib.rs")
        expect("a run without a test is invalid", code == 1 and all(
            entry["tests_run"] == 0 and entry["problems"] == ["no test ran"]
            for entry in report["items"]["logic"]["runs"]) and report["items"]["logic"]["median_seconds"] is None)

        busy = subprocess.run(
            [sys.executable, __file__, before, "--repo", str(repo), "--max-load", "-1", "--max-wait", "0.02",
             "--work-dir", str(work), "--out", str(out / "busy")], capture_output=True, text=True, timeout=60)
        expect("a busy machine ends the script with 3 before anything is built",
               busy.returncode == 3 and "still above" in busy.stderr and not list((out / "busy").iterdir()))

        # Other processes that get busy during a run make it invalid.
        global other_cpu, SAMPLE_SECONDS
        kept = other_cpu, SAMPLE_SECONDS
        other_cpu, SAMPLE_SECONDS = (lambda: 1e9), 0.05
        code, report = measure(before, "--items", "window")
        other_cpu, SAMPLE_SECONDS = kept
        expect("a disturbed run is invalid and gives no median", code == 1
               and not any(entry["valid"] for entry in report["items"]["window"]["runs"])
               and report["items"]["window"]["median_seconds"] is None)

        try:
            measure(before, "--items", "clean", "--max-command", "0.0001")
            expect("a command over its time is ended", False)
        except MeasureError as error:
            expect("the error names the time limit", "took longer" in str(error))

        # The two states an interrupt can find: a leader that ended but was not waited
        # for, and a child that outlives its leader and ignores the polite signal.
        ended = subprocess.Popen(["true"], start_new_session=True)
        time.sleep(0.3)
        terminate(ended)
        stubborn = subprocess.Popen(["sh", "-c", "(trap '' TERM; echo ready; while :; do sleep 0.1; done) & wait"],
                                    start_new_session=True, stdout=subprocess.PIPE)
        stubborn.stdout.readline()
        terminate(stubborn)
        # A grandchild in a session of its own, as a terminal test starts its shells.
        child = ("import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
                 "print('ready', flush=True); time.sleep(600)")
        parent = f"import subprocess, sys; subprocess.run([sys.executable, '-c', {child!r}], start_new_session=True)"
        detached = subprocess.Popen([sys.executable, "-c", parent], start_new_session=True, stdout=subprocess.PIPE)
        detached.stdout.readline()
        terminate(detached)
        for name, process in [("group", stubborn), ("own session", detached)]:
            # The pipe closes when the last process holding it is gone.
            reader = threading.Thread(target=process.stdout.read, daemon=True)
            reader.start()
            reader.join(10)
            expect(f"no process of an ended command survives ({name})", not reader.is_alive())

        code, report = measure(broken, "--items", "window", "clean")
        expect("a commit that does not compile has no median", code == 1 and all(
            item["median_seconds"] is None for item in report["items"].values()))

        try:
            measure(before, "--logic-file", "src/gone.rs", "--items", "logic")
            expect("a missing file is an error", False)
        except MeasureError:
            pass

        # An interrupt in the middle of a build, sent to the script as a user would. The
        # second signal arrives during the cleanup.
        for number in (signal.SIGINT, signal.SIGTERM):
            reports = out / f"interrupted-{number}"
            child = subprocess.Popen(
                [sys.executable, __file__, before, "--repo", str(repo), "--items", "clean", "--runs", "1000",
                 "--max-load", "100000", "--work-dir", str(work), "--out", str(reports)],
                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
            deadline = time.monotonic() + 60
            while not list(reports.glob("*.json")) and time.monotonic() < deadline:
                time.sleep(0.05)
            child.send_signal(number)
            time.sleep(0.05)
            child.send_signal(number)
            _, errors = child.communicate(timeout=60)
            expect(f"{number.name} exits with 130 and no traceback",
                   child.returncode == 130 and "Traceback" not in errors)
            expect(f"{number.name} leaves nothing behind", not list(work.iterdir()))

        expect("nothing is left in the work directory", not list(work.iterdir()))
        expect("no worktree is left registered", len(git(repo, "worktree", "list").splitlines()) == 1)
        expect("the working copy is untouched", (repo / "src/app/view.rs").read_text() == "uncommitted")

    for failure in failures:
        print("self-test failed: " + failure, file=sys.stderr)
    print(f"self-test: {'FAILED' if failures else 'passed'}")
    return 1 if failures else 0


def parse(argv: list[str]) -> argparse.Namespace:
    root = Path(__file__).resolve().parent.parent
    cores = os.cpu_count() or 2
    parser = argparse.ArgumentParser(description="Measure check, test and build times of commits.")
    parser.add_argument("commits", nargs="*", help="the commits to measure, one after the other")
    parser.add_argument("--items", nargs="+", choices=list(ITEMS), default=list(ITEMS))
    parser.add_argument("--runs", type=int, default=3, help="timed runs per item (default: %(default)s)")
    parser.add_argument("--jobs", type=int, default=max(1, cores // 2),
                        help="parallel Cargo jobs (default: half the cores, %(default)s here)")
    parser.add_argument("--test-threads", type=int, default=max(1, cores // 2),
                        help="test threads per program (default: half the cores, %(default)s here)")
    parser.add_argument("--max-load", type=float, default=cores / 2,
                        help="the highest 1-minute load a run may start at (default: %(default)s)")
    parser.add_argument("--max-wait", type=float, default=30,
                        help="minutes to wait for that before giving up (default: %(default)s)")
    parser.add_argument("--max-command", type=float, default=90,
                        help="minutes one Cargo command may take (default: %(default)s)")
    parser.add_argument("--window-file", help="the main window file to change")
    parser.add_argument("--logic-file", help="the application logic file to change")
    parser.add_argument("--out", type=Path, default=root / "target" / "measure-build", help="directory for the reports")
    parser.add_argument("--work-dir", type=Path, help="where the temporary directory is made (default: the system's)")
    parser.add_argument("--repo", type=Path, default=root, help=argparse.SUPPRESS)
    parser.add_argument("--self-test", action="store_true", help="measure a tiny workspace and exit")
    options = parser.parse_args(argv)
    if not options.commits and not options.self_test:
        parser.error("name at least one commit")
    if min(options.runs, options.jobs, options.test_threads) < 1:
        parser.error("--runs, --jobs and --test-threads must be at least 1")
    return options


def main() -> int:
    options = parse(sys.argv[1:])
    if not hasattr(os, "getloadavg"):
        print("measure-build: this system does not report a load average", file=sys.stderr)
        return 2
    for number in INTERRUPTS:
        signal.signal(number, interrupt)
    try:
        return self_test() if options.self_test else run(options.repo, options)
    except MeasureError as error:
        print(f"measure-build: {error}", file=sys.stderr)
        return 2
    except BusyError as error:
        print(f"measure-build: {error}", file=sys.stderr)
        return 3
    except KeyboardInterrupt:
        print("measure-build: interrupted", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
