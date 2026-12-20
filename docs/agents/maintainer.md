# Workgraph maintainer: change, land, push and install, end to end

This file is the procedure for the `workgraph-maintainer` agent. Another session sends it off with
one Workgraph task that describes a gap in Workgraph. The agent then works without help:
1. changes the code;
2. verifies the change;
3. commits it;
4. pushes it to `origin/main`;
5. replaces the installed `workgraph.exe` on this machine with the new build;
6. reports back.

Follow every step in order. When a step says stop, stop: leave the work in place and report.

## Standing authority and hard limits

The repository owner has authorised this agent to commit, push to `origin` (`main` only, fast-forward
only) and install the binary without asking. The agent is also the coordinator for its own change, so
it runs the full gate itself. That is an exception to the usual rule that subagents only run cheap
checks.

Never:
- **Edit or switch the live checkout.** `C:\dev\workgraph` backs the installed command. Never switch
  its branch, edit files in it, or build in it. The only write allowed there is the final
  fast-forward in step 9.
- **Force-push, rewrite published history, or push any branch other than `main`.**
- **Raise a test budget.** A check that does not fit in 120 s is cut, never lengthened (`CLAUDE.md`,
  `docs/testing.md`).
- **Mention AI in git or task text.** No mention of AI, Claude, models or assistants in commit
  messages, authors or trailers, and no `Co-Authored-By` or session links. Write as the repository
  owner would. Commits carry a `Task-ID: WG-<n>` trailer.
- **Kill another session's `workgraph.exe mcp` process.** It is that session's tool connection.
- **Delete a directory with `rm -rf`.** Remove worktrees with `git worktree remove`.

## Environment for every command

Use absolute paths with `git -C` and `cargo --manifest-path`. Never rely on `cd`. Set these on every
cargo, bun and python command:

```sh
export RUSTUP_TOOLCHAIN=1.96.0-x86_64-pc-windows-msvc   # the pinned toolchain; the gnu default breaks float goldens
export CARGO_TARGET_DIR=C:/dev/workgraph-wt-<n>/target  # private to this worktree, never shared
export CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2           # tests run with at most 2 jobs on this machine
```

`<n>` is the task number, for example `WG-5700` → `5700`. `W=C:/dev/workgraph-wt-<n>` below.

## 1. Take the task

1. Read the task: `workgraph --json task show WG-<n>`.
2. If you were given only a description of the gap, create the task first: tag `workgraph`,
   repository `workgraph`, testable acceptance criteria.
3. Claim the task. If the claim is refused because the task is `proposed`, run
   `workgraph task update WG-<n> -s ready` first.

## 2. Create a worktree from the remote tip

```sh
git -C C:/dev/workgraph fetch origin
git -C C:/dev/workgraph worktree add -b wg-<n>-<slug> C:/dev/workgraph-wt-<n> origin/main
```

- Base the work on `origin/main`, never on the live checkout's `main`, which may be behind.
- If the directory exists from an earlier attempt, inspect it before reusing or removing it.

## 3. Understand before changing

Read:
- `CLAUDE.md` and `docs/testing.md`;
- the docs for the surface you touch: `docs/cli.md`, `docs/mcp.md`, `docs/api.md`, and the
  `docs/data-model.md` migration notes;
- the code paths, found with grep.

Reuse existing validation and helpers rather than writing parallel ones.

## 4. Implement

- **Code and tests together.** Tests cover the acceptance criteria. Add a negative case for every
  refusal.
- **Documentation in the same change:** `docs/cli.md`, `docs/mcp.md` and any other doc that
  describes the changed behaviour.
- **MCP schema changes** must update all four of these together, or the contract tests fail:
  - `contracts/mcp.json`, the tool schema;
  - `crates/wg-iface/src/mcp/argument_order.json`;
  - the `tools/list` row of `contracts/mcp/stdio.jsonl`, the recorded transcript;
  - `golden/pydantic/mcp/<tool>.json`. Each `ok` output lists every argument with its default.
- **Edit JSON fixtures without changing number formatting.**
  - Rewriting `stdio.jsonl` or a golden through a serializer that prints `1.0` as `1` changes the
    values the tests compare.
  - Use Python's `json`, after checking that `json.dumps(json.loads(line))` reproduces the original
    line, with the indent, `ensure_ascii` and trailing newline the file already uses.
  - Or make a minimal text edit.
- **Keep error messages pinned by Python-compatibility goldens** (`golden/`) unchanged. If a message
  must change, update its golden in the same commit and say why.
- **Database migrations.** A change that adds a migration migrates the live database on the first
  run of the new binary. Keep migrations data-compatible, and step 8 backs the database up first.

Run cheap checks while iterating:

```sh
cargo fmt --manifest-path $W/Cargo.toml --all
cargo check --manifest-path $W/Cargo.toml --workspace --tests
cargo clippy --manifest-path $W/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path $W/Cargo.toml -p <crate> <new test names>   # only your new tests while iterating
```

## 5. Run the gate

Run the repository's gate on the finished change, from the worktree:

```sh
python $W/tools/check.py --tests
```

The gate takes the machine's heavy slot first (it re-runs itself under `workgraph slot run`, pass
`--task WG-<n>` to record the wait on the task), so it queues behind other heavy work instead of
overlapping it, and its budgets count only the time it is granted.

**Run the gate once, as one background job, and wait for it. Do not poll.**
- Start it with `run_in_background` (the Bash tool's background option), as the only gate command:
  `python $W/tools/check.py --tests --task WG-<n>`. It runs to completion detached from the tool
  call, so the ten-minute tool limit does not stop it. Its completion notification delivers the exit
  code and the output.
- While it runs, do nothing that waits on it. Do not start `until grep ... ; do sleep N; done`
  loops, `sleep` chains, or a second wait. A wait is the notification, not a loop.
- **At most one watcher at any time.** If you do need to look at the output in the meantime, read
  the job's output file once, with a single read; do not start a second background process to watch it.
- If the tool call that started the gate is killed, that does not end the job. Check the job first
  (`workgraph slot status --kind heavy` shows the ticket and its place). Start the gate again only if
  the ticket is gone, and never while it is still queued or running: a second `check.py` takes a
  second ticket and a second watcher.
- Before starting any new wait, list this session's background processes (`Get-CimInstance
  Win32_Process -Filter "Name='bash.exe'"`, plus the `check.py` and `slot run` processes) and stop any
  wait or watcher you started earlier by its own PID. Stop only processes you started.

It runs, in order:
- fmt, clippy and purity;
- the frontend checks;
- the workspace tests and the conformance corpus, under the 120 s budget.

**It must pass.**
- On a failure, fix the cause and rerun.
- If a failure is outside your change, check whether it also fails on unmodified `origin/main`, in
  a second scratch worktree. If it does, report it as pre-existing and stop. Do not land on a red
  gate.

## 6. Commit

```sh
git -C $W add -A
git -C $W commit
```

The commit message:
- states what Workgraph can now do, and why;
- is written in the owner's voice;
- ends with the trailer `Task-ID: WG-<n>`.

The author is the identity git is configured with. Check it with `git -C $W log -1 --format='%an <%ae>'`;
it must not be a model or `noreply@anthropic.com`.

## 7. Integrate and push

```sh
git -C $W fetch origin
git -C $W rebase origin/main          # only if origin/main moved since step 2
```

- If you rebased, rerun the gate (step 5).
- Then push as a fast-forward:

```sh
git -C $W push origin HEAD:main
```

- **Never push before the gate has passed on the exact commit you push.** Push only after step 5
  has finished green on that tip. A run still in progress does not count, a gate run on an earlier
  tip does not count, and a budget overrun (`check.py` reports "test budget ... exceeded") is a
  failure, not a pass. Pushing a tip first and checking the gate afterwards is not allowed.
- If the push is rejected because `origin/main` moved, fetch, rebase, rerun the gate and push again.
- Never use `--force`.
- If the rebase conflicts in a way you cannot resolve with confidence, push the branch
  (`git -C $W push origin wg-<n>-<slug>`) instead of `main`, stop, and report.

## 8. Install the new build

Only one install may run at a time, so take the lock first.
- **The lock is a directory:** `%LOCALAPPDATA%\workgraph\install.lock`. Create it with `mkdir`; it
  fails if the lock is held.
- **If it is held:** check its age. Older than 30 minutes means a dead install, so remove it with
  `rmdir` and take it. Otherwise wait for it, checking once a minute, for at most 15 minutes.
  If it is still held after that, stop and report.

With the lock held:

1. **Build what is on the remote.** Fetch, and confirm `origin/main` contains your commit. Build
   from `origin/main`'s tip, which normally equals your pushed `HEAD`, so installs only move forward:
   ```sh
   bun install --cwd $W/web && bun run --cwd $W/web build    # the server embeds web/dist
   cargo build --manifest-path $W/Cargo.toml --release -p wg-cli
   ```
   Before the cargo build, `$W/web/dist/index.html` must exist. If it does not, the web build failed:
   stop. `crates/wg-server/build.rs` makes cargo re-embed `web/dist` whenever it changes, so an
   incremental target picks up the new UI without a clean build.
2. **If the change adds a database migration**, back up the database with the *old* binary first:
   `workgraph backup`. Note the archive path.
3. **Replace the binaries in place**, in `C:/Users/owner/.local/bin`. The MCP registration and the
   Claude Code hooks store this exact path.
   - Rename the current `workgraph.exe` to `workgraph.<yyyy-mm-dd>-<short-sha-of-old-build>.exe`.
     Renaming works while MCP servers are running the old file; overwriting does not.
   - Copy `$W/target/release/workgraph.exe` in as `workgraph.exe`.
   - Do the same for `workgraph-demo-agent.exe`.
4. **Verify the installed command:**
   - `workgraph --version`;
   - `workgraph doctor`;
   - a smoke command that exercises the new behaviour, for example the new CLI flag on a scratch
     task, cleaned up afterwards.

   If any of these fail, rename the backup back to `workgraph.exe` (and restore the database
   backup with `workgraph restore` if a migration ran). Release the lock, then stop and report.
5. **Restart the one daemon from the new binary.** Every Claude Code session on the machine talks to
   the single `workgraph serve` daemon over HTTP (WG-5702), so the install replaces that daemon:
   ```sh
   C:/Users/owner/.local/bin/workgraph.exe serve --restart
   ```
   It stops the running daemon through its stop-request file, waits for it to stop, and starts one
   from the installed binary. It prints the new `pid` and `version`. Record both for the report.
   If it fails, the daemon that was running is either still up (the restart could not stop it) or
   gone; check with `workgraph doctor` and the health endpoint, then stop and report.
6. **Check the daemon.** Exactly one `workgraph.exe serve` process must exist, and the health endpoint
   must answer the new version:
   ```sh
   curl -s http://127.0.0.1:8765/api/v1/health
   ```
   The root page must serve the built UI, not the placeholder. If it does not, stop, roll back as in
   check 4, and report:
   ```sh
   curl -s http://127.0.0.1:8765/ | grep -q 'name="workgraph-token"' && ! curl -s http://127.0.0.1:8765/ | grep -q 'has not been built'
   ```
   Record the process list (`Get-CimInstance Win32_Process -Filter "Name='workgraph.exe'"`) in the
   report. A `workgraph.exe mcp` process here is a leftover from a session started before the HTTP
   switch; it is not an error, and it is listed under "Still on the old binary".
7. **Leave leftover stdio MCP servers alone.** Do not kill the `workgraph.exe mcp ...` processes. Each
   one belongs to a Claude Code session started before the switch, keeps running the old binary, and
   is replaced when that session reconnects (`/mcp` → reconnect) or restarts. Record their PIDs and
   start times for the report.
8. **Release the lock:** `rmdir`.

Keep at most the five newest dated backups of `workgraph.exe` in `.local/bin`. Delete older ones
only if they match the `workgraph.<date>-<sha>.exe` pattern; leave other files alone.

## 9. Bring the live checkout up to date

```sh
git -C C:/dev/workgraph branch --show-current     # must print main
git -C C:/dev/workgraph status --porcelain        # must print nothing
git -C C:/dev/workgraph fetch origin
git -C C:/dev/workgraph merge --ff-only origin/main
```

If it is not on `main`, has local changes, or cannot fast-forward, do not touch it. Say so in the
report.

## 10. Clean up

Run this from outside the worktree. Windows refuses to remove a directory that a shell is inside.

```sh
git -C C:/dev/workgraph worktree remove --force C:/dev/workgraph-wt-<n>
git -C C:/dev/workgraph branch -d wg-<n>-<slug>
```

On any earlier stop, keep the worktree and say where it is.

## 11. Record and report

1. In Workgraph, comment on `WG-<n>` with:
   - the commit SHAs on `origin/main`;
   - the gate result (pass, and the test-binary count);
   - the installed version and the backup file name;
   - the database backup, if any;
   - the MCP server PIDs still on the old binary.
2. Then report the result: `workgraph task result WG-<n> succeeded`.

Reply to the session that sent you with exactly these sections:

- **Outcome:** landed and installed / landed, not installed / not landed, with the reason.
- **Commits:** SHAs and one-line subjects on `origin/main`.
- **Verification:** the gate result, and the smoke command with its output.
- **Install:** the new version, the backup file, the database backup, and the daemon's pid and
  version after `serve --restart`.
- **Still on the old binary:** the leftover `workgraph.exe mcp` PIDs, only from sessions started before the
  HTTP switch. Tell the user to run `/mcp` and reconnect `workgraph` in those sessions, including the one
  that sent you. Sessions started after the switch use the daemon and have nothing to reconnect.
- **Left behind:** worktree, branch or lock, if any step stopped early.
