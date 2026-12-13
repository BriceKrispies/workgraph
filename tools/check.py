"""Unified quality gate: `python tools/check.py` (add --no-web to skip the frontend).

Runs, in order: the Rust steps (cargo fmt check, clippy with
warnings denied, `cargo purity`) and, when the frontend dependencies are installed, bun run
typecheck / test / build. Add --tests to also run the Rust tests (`cargo test --workspace`) and the
conformance corpus against the Rust binaries; only
stack verification passes it, since per-change runs stay cheap.

Every step that runs tests has a hard wall-clock budget of TEST_BUDGET_SECS (120 s). A test run
that outlives it is killed with its process tree and fails as "test budget of 120 s exceeded
(<step>)". Test binaries are built in their own unbudgeted step first, so the budget only covers
running them. A check that does not fit the budget is cut from this gate, never given more time.

The gate is heavy, so it takes the machine's heavy slot first: when the installed `workgraph` has
`slot run`, the gate re-runs itself under `workgraph slot run --kind heavy`, and that queue is
where it waits for its turn. The test budgets above are measured inside the granted slot, so they
count only the time the gate actually runs, never the time it queued. A run that is already inside
a slot (the token variable below is set), `--no-slot`, or a `workgraph` without `slot` runs
directly.

Exits non-zero on the first failing step.
"""

from __future__ import annotations

import argparse
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# The wall-clock budget of one test run. It is a ceiling, not a default to raise.
TEST_BUDGET_SECS = 120

# The variable `workgraph slot run` sets for the command it runs: the lease the command holds.
SLOT_TOKEN_VAR = "WORKGRAPH_SLOT_LEASE"


def slot_command(argv, env, exe, has_slot, task=None):
    """The command that re-runs this gate under the heavy slot, or None to run it directly.

    `argv` is this script's own arguments, `env` the environment, `exe` the `workgraph` executable
    (or None), `has_slot` whether that executable has the `slot` commands. The gate is not wrapped
    when it already holds a slot (a lease is in the environment), when there is no `workgraph`, or
    when the installed one predates `slot`.
    """
    if env.get(SLOT_TOKEN_VAR) or not exe or not has_slot:
        return None
    wrapped = [exe, "slot", "run", "--kind", "heavy", "--label", "tools/check.py"]
    if task:
        wrapped += ["--task", task]
    return wrapped + ["--", sys.executable, str(Path(__file__).resolve()), *argv]


def installed_has_slot(exe):
    """Whether `exe` answers `slot status`, so it can queue and run commands."""
    try:
        done = subprocess.run(
            [exe, "slot", "status", "--json"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
            timeout=60,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return done.returncode == 0


def step(name: str, argv: list[str], cwd: Path = ROOT) -> None:
    """Run an ordinary (non-test) step; it has no time budget."""
    print(f"\n==> {name}: {' '.join(argv)}", flush=True)
    started = time.monotonic()
    result = subprocess.run(argv, cwd=cwd, check=False)
    elapsed = time.monotonic() - started
    if result.returncode != 0:
        print(f"FAILED: {name} (exit {result.returncode}, {elapsed:.1f}s)")
        raise SystemExit(result.returncode)
    print(f"ok: {name} ({elapsed:.1f}s)")


def kill_tree(proc: subprocess.Popen[bytes]) -> None:
    """Kill a process and everything it started. A plain kill leaves children behind on Windows."""
    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    else:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    proc.kill()
    proc.wait()


# Git's background housekeeping (`git maintenance run --auto` and `gc --auto`) starts a process
# after most commits the test fixtures make. No test asserts on it, and on a loaded machine each
# process costs seconds of the budget, so every test step turns it off.
TEST_GIT_ENV = {
    "GIT_CONFIG_COUNT": "2",
    "GIT_CONFIG_KEY_0": "maintenance.auto",
    "GIT_CONFIG_VALUE_0": "false",
    "GIT_CONFIG_KEY_1": "gc.auto",
    "GIT_CONFIG_VALUE_1": "0",
}


def test_jobs() -> int:
    """Parallel jobs for the conformance run: the test-thread cap when one is set, else the CPU count."""
    cap = os.environ.get("RUST_TEST_THREADS", "").strip()
    return int(cap) if cap.isdigit() and int(cap) > 0 else (os.cpu_count() or 4)


def test_step(name: str, argv: list[str], cwd: Path = ROOT) -> None:
    """Run a test step under the test budget. Past TEST_BUDGET_SECS it is killed and fails."""
    print(f"\n==> {name}: {' '.join(argv)} (budget {TEST_BUDGET_SECS} s)", flush=True)
    started = time.monotonic()
    proc = subprocess.Popen(
        argv, cwd=cwd, start_new_session=os.name != "nt", env={**os.environ, **TEST_GIT_ENV}
    )
    try:
        code = proc.wait(timeout=TEST_BUDGET_SECS)
    except subprocess.TimeoutExpired:
        kill_tree(proc)
        print(f"FAILED: test budget of {TEST_BUDGET_SECS} s exceeded ({name})")
        raise SystemExit(1) from None
    elapsed = time.monotonic() - started
    if code != 0:
        print(f"FAILED: {name} (exit {code}, {elapsed:.1f}s)")
        raise SystemExit(code)
    print(f"ok: {name} ({elapsed:.1f}s)")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--no-web", action="store_true", help="skip frontend checks")
    parser.add_argument(
        "--tests",
        action="store_true",
        help="also run `cargo test --workspace` (used by stack verification only)",
    )
    parser.add_argument("--no-slot", action="store_true", help="run now instead of queueing for the heavy slot")
    parser.add_argument("--task", help="the task key the gate runs for; its slot wait and hold time are recorded on it")
    args = parser.parse_args()
    if not args.no_slot:
        exe = shutil.which("workgraph")
        own = [a for a in sys.argv[1:] if a != "--no-slot"]
        wrapped = slot_command(own, os.environ, exe, bool(exe) and installed_has_slot(exe), args.task)
        if wrapped:
            print(f"==> waiting for the heavy slot: {' '.join(wrapped[:6])} ...", flush=True)
            raise SystemExit(subprocess.run(wrapped, check=False).returncode)
    cargo = shutil.which("cargo") or "cargo"
    step("cargo fmt", [cargo, "fmt", "--all", "--check"])
    step("cargo clippy", [cargo, "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
    step("cargo purity", [cargo, "purity"])
    if args.tests:
        step("cargo test build", [cargo, "test", "--workspace", "--no-run"])
        test_step("cargo test", [cargo, "test", "--workspace"])
        # The conformance corpus runs the optimised binaries: a debug `workgraph` starts about five
        # times slower, and the corpus is mostly process starts. The install step builds the same
        # release profile, so this build is reused there.
        step("cargo build bins (release)", [cargo, "build", "--release", "--workspace", "--bins"])
        bin_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release"
        exe = ".exe" if os.name == "nt" else ""
        test_step(
            "conformance check",
            [
                str(bin_dir / f"wg-conformance{exe}"),
                "check",
                "--jobs",
                str(test_jobs()),
                "--scenarios",
                "tests/conformance/scenarios",
                "--golden",
                "tests/conformance/golden",
                "--env",
                f"PATH={bin_dir}",
                "--rust",
                str(bin_dir / f"workgraph{exe}"),
            ],
        )
    web = ROOT / "web"
    bun = shutil.which("bun")
    if args.no_web:
        print("\n(skipping frontend checks)")
    elif bun and (web / "node_modules").exists():
        step("web typecheck", [bun, "run", "typecheck"], cwd=web)
        test_step("web unit tests", [bun, "run", "test"], cwd=web)
        step("web build", [bun, "run", "build"], cwd=web)
    else:
        print("\n(frontend dependencies not installed; run `bun install --cwd web` to include web checks)")
    print("\nall checks passed")


if __name__ == "__main__":
    sys.exit(main())
