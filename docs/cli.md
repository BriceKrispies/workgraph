# CLI

`workgraph --help` lists every group; each command has `--help`. Global options:

| Option | Effect |
| --- | --- |
| `--json` (anywhere) | Machine-readable JSON on stdout; errors as `{"error": {"code","message","details"}}` |
| `--home DIR` | Use an isolated Workgraph home (same as `WORKGRAPH_HOME`) |
| `-w/--workspace SLUG` | Default workspace for the invocation (same as `WORKGRAPH_WORKSPACE`) |
| `--agent NAME` (on `task claim`, `task comment`, `task progress`, `task result`, `task complete`) | Act as `agent:NAME`; default from `WORKGRAPH_AGENT` (see [Acting as an agent](#acting-as-an-agent)) |

Exit codes: `0` success, `1` unexpected error, `2` validation, `3` conflict (state, version,
busy resource), `4` not found, `5` permission denied, `6` provider unavailable, `7` configuration.

## Command groups

| Group | Commands |
| --- | --- |
| `init`, `doctor` | create storage/schema/first workspace; health checks (`--verify-events`) |

### Doctor timeouts

`doctor` (and `--json doctor`) reports a `stack full checks` warning naming each repository that no full check covers while `stacks.auto_accept` is on (such a stack cannot verify, so it never lands; WG-6243). `doctor` (and `--json doctor`) bounds every check at **5 seconds**. That covers the `git --version`
probe, the database integrity scan, and each LLM provider and agent adapter probe (an Ollama or
OpenAI-compatible endpoint that does not answer, an agent executable that does not resolve). The
checks run one after another, so a run that hits the bound on every check takes at most 5 seconds
per check it runs. A check that runs out of time is reported as a warning naming it, with the
detail `timed out after 5 s`, and the run still ends with its verdict. The integrity scan is
interrupted at the bound, so a large database does not stall the command. The other database reads
in `doctor` are small and are bounded only by the store's 15-second busy timeout when another
process holds the write lock. The same 5-second bound applies to the endpoint probes of
`GET /api/v1/llm/health` and `GET /api/v1/agents`.
| `serve` | HTTP API + UI + Streamable HTTP MCP at `/mcp/` + in-process worker (`--no-worker`, `--no-mcp`); binds only `--host` (loopback by default); `--lan` (opt-in, or `server.lan = true`) also serves paired devices on the local network, `--local` turns that off; `--ensure`, `--restart` and `--passive` run the one daemon (see [below](#the-daemon)) |
| `mcp` | MCP server over stdio (default) or HTTP; `--agent-name`, `--grant run:start` |
| `workspace` | `create`, `list`, `show`, `use`, `archive`, `set --allowed-root --review-on-land on|off` |
| `project` | `create`, `list`, `show`, `update` (`--name`, `--description`, `--status`), `add-repo`, `remove-repo`, `rename-term PROJECT --from OLD --to NEW [--keep TOKEN]... [--dry-run]` (renames a word, such as a language's name, across the project's live records: open tasks' title, description, acceptance criteria and file paths; every task's tags; the project's slug, name and description; its repositories' names and descriptions; and every string in the checks of verification configs scoped to them. Accepted, cancelled and archived tasks keep their text as records and take only the renamed tags. The word matches in three spellings (`rho`, `Rho`, `RHO`) when no letter precedes it and no letter of its case follows, so `rhombus` stays; `--keep` protects tokens that contain it but are not it. Each change is an ordinary event with reason `rename OLD to NEW` and queues no reclassification. A rewritten absolute path in a check that names nothing on disk is reported; checkout paths are not moved) |
| `repo` | `register`, `list`, `show`, `refresh`, `status`, `update`, `remove`, `remove-checkout`, `depend` |
| `task` | `create [--group] [--distinct-reason TEXT]` (refused when a similar open task exists in the same repository or project; the reason lets it through and is stored in `metadata.distinct_reason`; see `tasks.duplicate_check` in [Configuration](configuration.md)), `list`, `ready`, `promote-ready [--tag T] [--project P] [--dry-run]` (moves every backlog task whose dependencies are all accepted to `ready` in one transaction and prints the promoted keys; skips tasks with children and tasks tagged `parked`), `show REF...` (one or more refs, see [Showing several tasks](#showing-several-tasks)), `contract-check TASK --model M [--target 0.8]` (triage: `not_delegable`, `incomplete`, `split` or `leaf`, with the missing contract fields, reasons and the predicted success, labelled an inference; `--json` for the verdict), `update [--group \| --no-group]`, `group-convert [--task KEY]... [--tag T]... [--project P] [--under KEY] [--all] [--dry-run]` (turns the scoped workspace parents into groups, see [Groups](task-lifecycle.md#groups); `--task`, `--tag`, `--project` and `--under` narrow the parents, and a parent must match every filter given; `--under` takes the key and its subtree; a conversion with no filter is refused, and `--all` converts every parent but cannot be combined with a filter; a parent that holds work is skipped and listed, a requested key that is not a parent is listed as skipped, and the report names the groups that close at once; `task list` shows `n/m accepted` for each group), `bulk-update`, `claim`, `release`, `complete`, `accept`, `close-delivered REF -m REASON [--commit SHA] [--drop-dependency REF]...` (records backlog, blocked or ready work as already delivered; see [Closing work as delivered](#closing-work-as-delivered)), `reject`, `comment [--file PATH \| -]` (the text is the body argument, or with `--file` the file verbatim, `-` reading standard input; `--file` and the argument are not both), `progress`, `result`, `depend`, `relate`, `link-repo`, `archive`, `history`, `graph` (`--project`, `--repo`, `--open`), `metrics record REF --round R --seq N --values JSON\|@FILE [--source TEXT]` (stores numeric metrics for one round against a task; each metric is a row, and recording the same task, round and metric again keeps the earlier value as history; a non-numeric value is refused) / `metrics series (--parent KEY \| --tag T \| REF...) [--metric GLOB]` (one row per metric and one column per round in `seq` order, with the change from the previous round as `delta`; `--json` returns the same data; `--metric` takes a glob such as `gpu_ms.*`), `intake list [--repo R] [--project P]` / `intake admit KEY... [--ready]` / `intake merge KEY... --into TARGET` / `intake drop KEY... --reason TEXT` (triage of `proposed` tasks, which agents create through MCP; exit 3 when a key failed), `triage-apply FILE [--dry-run] [--source TEXT]` (applies a JSON array of triage verdicts; see [Triage verdicts](#triage-verdicts)), `import-breakdown FILE --section TEXT --parent KEY [--tag T]... [--project P] [--repo R] [--dry-run]` (creates or updates the tasks of one markdown section; see [Importing a breakdown](#importing-a-breakdown)) |
| `decision` | `list [--status open\|decided\|withdrawn\|all]`, `show ID`, `request TASK --question Q [--option "label::detail"]... [--recommend N]` (options are lettered a, b, ... in order; `--recommend` is the 1-based position of the recommended one; no `--option` asks for free text; tags the task `needs-decision`), `choose ID (--option OPTION_ID \| --other TEXT) [--note TEXT]` (answers or changes the answer; the last open decision on a task clears `needs-decision` and `parked`), `withdraw ID [--reason TEXT]`. `ID` may be the 8-character prefix `list` prints. See [Decisions](api.md#decisions) |
| `experiment` | `create SLUG --title T [--question Q] --protocol @file.json\|JSON`, `list [--status]`, `show EXP` (protocol summary and trials in order), `freeze EXP` (validates the protocol, freezes it and starts the experiment), `close EXP`, `trial add EXP TASK --arm A --phase P [--band N]` (a planned trial of a running experiment), `trial show TRIAL`, `trial start TRIAL` (clones the task's replay base into a fresh single-branch clone with no remote, runs the protocol's `setup`, prints the worktree, branch, base sha and brief), `trial grade TRIAL [--timeout S]` (runs the oracle and gates in the clone and records the outcome; a failure with flags is classed `gaming`), `trial classify TRIAL --cause C --source human\|agent\|mechanical [--notes N]`, `next EXP` (the pending trial, or a newly planned one from the protocol, or `done` with the reason), `report EXP` (per arm: bands with Wilson intervals, size fit with bootstrap intervals, usage, failure causes, invalid trials; `--json` for the data), `fit --model M [--repo-penalty X] [--feature-penalty X] [--samples N] [--seed S]` (fits the success predictor for one model over every graded trial with ex-ante features, stores the fit with its data cutoff and trial ids, and bootstraps it), `predict --model M (--task TASK \| --repo R --lines N --files F --packages P,Q) [--fit ID]` (probability of success with a 95% interval and the fit it came from; labelled an inference; `--packages` is a comma-separated list, may be empty) (see [Experiments](data-model.md#experiments)) ; `replay scan --repo R [--rev REV] [--limit N] [--min-lines N] [--max-lines N] [--include-excluded]` (commits that could become replay tasks, with size band and exclusion reasons), `replay create --repo R SHA... [--validate] [--oracle-template JSON-list] [--env K=V]... [--timeout S]` (one replay task per commit: `created`, `exists`, `skipped` or `rejected`) |
| `stack` | `create PARENT` (stacks the children linked to a repository of the stack: the parent's repositories, or, when the parent is linked to none, its children's; other children are left out, WG-6243), `show PARENT` (repositories with base, integration branch and tip; children in merge order), `list [--all]`, `add PARENT TASK` and `remove PARENT TASK` (change the children of the active stack), `close PARENT` (abandons an `integrating` stack that has no children, so `stack list` no longer shows it as active; refused while children remain), `readmit PARENT TASK` (queue an ejected or pending child for integration again without re-running its fast gate, for an ejection caused outside the change), `eject PARENT TASK -m REASON` (eject a merged child the evidence already names as the failure and rebuild without it, skipping bisection), `history PARENT` (the stack's events in order, with their verification runs), `integrate PARENT` (queues merging the ready children onto each repository's integration branch), `verify PARENT` (queues full verification of the integration tip, bisecting and ejecting a failing child). Acceptance goes through `task`: `task accept PARENT` (or `--manual --reason`) lands a verified stack on the default branch, refused with `landing: deferred` when the default branch moved and the stack is rebuilt to verify again; `task accept CHILD` accepts one child alone and removes it from its stack; `task reject PARENT` leaves the stack as it is (see [Git](git.md#stack-landing)) |
| `attempt` | `list`, `show`, `create`, `start TASK [--agent-name N] [--adapter A] [--model M] [--isolation worktree\|in_place]`, `adopt TASK --ref REF [--repository NAME]` (records an attempt whose head is REF, for work made outside Workgraph, and runs the submit gate on it: a stack child's fast checks run in a worktree at REF; see [Git](git.md) for how a stack merges it), `submit ATTEMPT [--failed] [--summary TEXT] [--error TEXT]`, `abandon ATTEMPT [--reason TEXT]` (an external attempt whose agent stopped without submitting: marked abandoned, the task returns to ready and its worktrees are released), `finish`, `compare`, `manifests` |
| `agent` | `list`, `add-command` |
| `run` | `start [--wait]`, `get`, `watch`, `cancel`, `retry`, `rerun`, `schedule [--dry-run/--explain]`, `decompose [--create]` |
| `verify` | `config`, `configs`, `run [--tier fast\|full]`, `runs`, `failures` |
| `worker` | `run [--once/--kind]`, `list`, `recover` |
| `job` | `list`, `show`, `stats`, `cancel`, `retry`, `enqueue`, `compact` |
| `git` | `sync [--full]`, `log`, `show`, `link`, `unlink`, `changes`, `diff`, `surface`, `analyze`, `worktrees`, `cleanup-worktrees [--apply]`, `install-hook` |
| `tracker` | `list` (configured connections), `sync NAME [--full] [--queue]` (mirrors a Jira connection's issues into tasks now and prints the report; `--queue` enqueues a `tracker_sync` job and prints its id), `status [NAME]` (cursor, last sync, tracked task counts, unresolved pull request repositories; all connections when no name). Read-only towards Jira; see [Configuration](configuration.md#issue-trackers) |
| `classify` | `request [--now]`, `show`, `confirm`, `promote`, `reclassify`, `gold`, `evaluate`, `evaluations`, `disagreements` |
| `search` | full-text / semantic / hybrid; `--similar-to KEY`; `--reindex` |
| `analytics` | `metrics`, `query`, `overview`, `compare`, `coupling`, `failures`, `subagents`, `time`, `bottlenecks`, `estimate`, `history`, `export`, `retrospective` |
| `automation` | `list`, `create`, `update`, `show`, `enable`, `disable`, `trigger`, `preview`, `runs`, `notifications`, `catalog`, `process` |
| `claude` | `install [--mcp]`, `uninstall`, `status`, `replay`, `bind`, `unbind`, `sessions`, `mcp-config`, `hook` |
| `config` | `show`, `path`, `validate`, `migrate`, `set` |
| `ps` | `[--watch] [--interval SECS] [--root DIR]... [--gpu-queue DIR] [--idle-min N] [--queue-min N] [--log-idle-min N] [--tree-idle-min N] [--min-free-gb G] [--sat-pct P] [--sat-min N] [--hog-min N] [--all]` (see [Oversight](#oversight-ps)) |
| `slot` | `acquire [--kind K] [--task KEY] [--label TEXT] [--priority P] [--timeout SECS] [--ttl SECS] [--owner-pid PID]`, `run [--kind K] [--task KEY] [--label TEXT] [--priority P] [--timeout SECS] [--ttl SECS] -- CMD ARGS...`, `release LEASE`, `heartbeat LEASE`, `status [--kind K]`, `capacity [--kind K] [N] [--hold-limit SECS] [--idle-window SECS]`, `hold LEASE` (started by `acquire`) (see [Heavy-slot queue](#heavy-slot-queue-slot)) |
| `ui` | `open [PAGE]`: open a page of the web UI in the default browser, starting `workgraph serve` if nothing answers (see [below](#ui-open)); `screenshot [PAGE]`: capture a page of the running web UI to a PNG (see [below](#ui-screenshots)) |
| `backup`, `restore` | consistent online backup zip; verified restore with safety copy and forward migration |
| `export`, `import` | `export workspace FILE.jsonl`, `export analytics`; `import FILE.jsonl` |
| `events` | `list`, `verify` |
| `demo` | `e2e`, `seed` |

Worktree discovery: `repo register` and `repo refresh` run `git worktree list` and record each linked worktree (kind `worktree`) and the main working tree (kind `clone`) as a checkout of the same repository. Workgraph's managed worktrees, bare entries and paths outside the workspace's allowed roots are not added; the skipped paths are listed in the repository's `health_detail.skipped_worktrees`. Refresh marks worktrees that were removed or are reported as prunable as unavailable, and records `repository.checkout_discovered` / `repository.checkout_lost` events.

`repo update` takes `--track BRANCH` and `--untrack BRANCH` (both repeatable) to edit the repository's
tracked branches. Git sync scans the tracked branches first and then only the first 20 local branches,
so a branch that matters in a repository with many branches should be tracked explicitly. Changing
`--default-branch` also adds the new default to the tracked branches when it is not tracked yet; existing
entries are kept.

`repo update --integration-branch BRANCH` names the branch finished work lands on (an empty value clears it);
`repo show` prints it. When git sync finds a commit with a `Task-ID` trailer reachable from that branch (or, with
none set, from the integration branch of the repository's most recent stack), the task moves from backlog, ready,
blocked, claimed or running to awaiting_review, with a comment naming the commit and branch. Tasks in any other
status, and commits that only mention a task in the body, are left alone. `workspace set --review-on-land off`
turns this off for a workspace.

## Promoting ready work

`task promote-ready` finds the backlog tasks whose dependencies are all accepted and moves them to `ready`,
without one `task show` per task. A scope is required: `--tag` (repeatable), `--project`, or `--all` for every
backlog task in the workspace (`--all` cannot be combined with the others). The result lists the keys that moved and
a count per project; `--dry-run` reports the same and changes nothing. Each backlog or proposed task in scope that stays where it is is listed under `skipped` with its reason (a proposed task needs `task intake` first; a task with children, a `parked` tag, or unaccepted dependencies are the other reasons), so a dry run that promotes nothing says why. A task with no dependencies counts as having
them all accepted.
Tasks with children are skipped (they are rolled up, not claimed), as are tasks tagged `parked` and archived
tasks. Dependencies count as accepted under the same rule as `task ready` (including a sibling already
integration-ready in an active stack).

`task accept TASK --promote-dependents` promotes the direct backlog dependents of TASK that are fully satisfied
after the acceptance, with the same skip rules. Its JSON output is the acceptance with a `promoted` list added.

## Closing work as delivered

`task close-delivered REF -m REASON [--commit SHA] [--drop-dependency REF]...` records work that was done
outside Workgraph (merged by hand, shipped on another branch, superseded) as accepted, in one command. The MCP
tool `task_close_delivered` does the same with the arguments `task`, `reason`, `commit` and
`drop_dependencies`.

- **Statuses.** It applies to a task in `backlog`, `blocked` or `ready`. Other statuses are refused: awaiting,
  claimed, running and failed work goes through `task accept` (or its review), accepted work is already done, and
  a cancelled task is reopened first.
- **Evidence.** `-m REASON` is required by the command and must not be blank. The reason is recorded on the
  acceptance (`mode` `delivered`, with the actor) and on the status change, whose reason reads
  `already delivered: REASON`. `--commit` takes a hexadecimal SHA of 4 to 64 digits and is recorded on the
  status change; it does not create a git link (use `task link-commit` for that).
- **Permission.** It needs `task.accept`, as an acceptance does. Agents without it are refused, including over MCP.
- **Dependencies.** An unaccepted dependency refuses the close and is listed as `blocked_by`. Name it with
  `--drop-dependency REF` (repeatable) to drop its edge. Each dropped edge is removed and recorded as a
  `task.dependency_removed` event before the close. A name that is not a dependency of the task is refused, and
  an edge the tracker made can only be dropped by the tracker.
- **Cancelled dependencies do not block.** A dependency in `cancelled` no longer blocks acceptance, by this command,
  by `task accept` and by stack landing, and no drop is needed for it. Cancelled work is never accepted, so waiting
  for it would block the dependent forever, and scheduling already treats a cancelled dependency as satisfied. Its
  edge stays in place.
- **Refused for tracked and stacked work.** A task tracked by an external tracker is closed by the tracker, and a
  parent or item of an active stack is landed by its stack.
- **History.** The close is one transaction: the dropped edges, the acceptance and the `task.status_changed` event
  to `accepted`. Dependents are refreshed as for any acceptance.

```sh
workgraph task close-delivered WG-40 -m "shipped in the 2026.11 release, reviewed" --commit 9f2c7a2 --drop-dependency WG-38
```

## Importing a breakdown

`task import-breakdown FILE.md --section "HEADING" --parent KEY` turns one section of a planning document
into tasks. The section runs from its heading to the next heading of the same or a higher level.

- A task is a bold line at the start of a line: `**V12 Title**`, `**V1. Title**`, `**FD-01 Title**`. An id may end
  in one lowercase letter, as in `**PKG-00a Title**`. The text under it, up to the next task header, is the description.
- A ranged header, `**GV-01 to GV-21 Name**`, is followed by a markdown table whose first column holds one id per
  row. Each row becomes a task titled `Name: <second column>`; its description is the block text plus the row.
  A table may also have `Deps` and `Tier` columns (as the interface tables of `docs/rust-rewrite.md` do); those
  apply to their row only.
- `Depends on:` or `Deps:` lists name other ids (`SC-01 to SC-36` expands) or existing task keys (`WG-12`).
  Anything else in such a list (`Q1 answered`) stays in the description and is reported as unresolved.
  A task with an unresolved item stays in `backlog`.
- An `Acceptance:` line followed by `- ` bullet lines, inside a task's text, gives the task its acceptance
  criteria, one per bullet. The list ends at the first line that is not a bullet, and those lines are not repeated in
  the description. A ranged table may have an `Acceptance` column; its cell is split on `;` into that row's criteria.
- `Tier: mid` and `Tier: top` add the tags `tier-mid` and `tier-top`. `--tag` adds a tag to every task, `--parent`
  sets the parent of every task, and `--project` and `--repo` apply to the tasks this run creates.
- A task whose dependencies are all accepted (or that has none) is `ready`; the rest are `backlog`.
- Each task stores `metadata.breakdown_id` (its id) and `metadata.breakdown_doc` (the file's absolute path, a `#`,
  then the section heading). A re-run finds those tasks and updates their title, description, tier and `--tag`
  tags, parent, acceptance criteria and new dependencies; unchanged tasks are left alone, and a `backlog` task whose
  dependencies are now accepted becomes `ready`. Acceptance criteria are updated only for a task still in `backlog` or
  `ready`; a started task keeps its own. A re-run never creates a duplicate and never removes a dependency or changes the
  status of a task that has started (remove a stale dependency with `task depend --remove`).
- The whole section is validated before any write (a missing heading, a ranged block without a table, or a repeated
  id is refused). `--dry-run` prints the plan with `key` empty for tasks it would create and changes nothing.
- Output is a table of id, key, action (`created`, `updated`, `unchanged`), status, criteria (the number of
  acceptance criteria) and title, followed by the unresolved dependencies. With `--json` it is `{"tasks": [...], "map": {id: key}, "unresolved": [...], "counts": {...}, "dry_run", "source"}`.
  Each entry of `tasks` has `id`, `key`, `title`, `action`, `status`, `depends_on`, `tags`, `description` and
  `acceptance_criteria` (a list). These are the values the task holds after the import, or would hold on a dry run:
  for a task that has started, its own stored criteria and description are shown.

The MCP tool `task_import_breakdown` takes the document text (`markdown`), `section`, a `source` name for the
metadata, `parent`, optional `tags`, `project`, `repository` and `dry_run`.

```sh
workgraph task import-breakdown docs/rust-rewrite.md --section "9. Task breakdown" --parent WG-3362 --dry-run
workgraph --json task import-breakdown docs/rust-rewrite.md --section "9. Task breakdown" --parent WG-3362
```

## Triage verdicts

`task triage-apply FILE` applies a JSON array of verdicts written by a read-only review of old tasks. Each element:

```json
{"key": "WG-312", "verdict": "resolved", "summary": "...", "evidence": ["..."],
 "rewrites": [{"title": "...", "description": "...", "files": ["..."], "acceptance_criteria": ["..."], "size": "one-file"}],
 "duplicate_of": [], "decision": null, "command": null}
```

| Verdict | Effect |
| --- | --- |
| `resolved`, `obsolete` | comment, tag `triage:<verdict>`, move to `cancelled` (reason `triage: <verdict>`) |
| `open` | one new task per rewrite (`follows_up` the original; priority, projects and repositories copied; tags = the original's minus `wg136` and `kind:*`, plus `triaged` and `scope:<size>` (what the change touches: one-file, one-crate, several-crates; legacy small/medium/large read as those)); each key in `duplicate_of` (open work an existing task already tracks) gets a `duplicates` relation from the original instead of a new task; then the original is commented, tagged `triage:superseded` and cancelled |
| `needs-decision` | comment with the decision, tags `needs-decision` and `triage:needs-decision`; status unchanged. `decision` is prose, or an object `{"question": "...", "options": [{"label": "...", "detail": "...", "recommended": true}]}` (an option may be a bare label string) that also opens a structured [decision](api.md#decisions) on the task |
| `needs-run` | comment with the `command` that confirms it, tag `triage:needs-run`; status unchanged; `command` is required |
| `unclear` | comment, tag `triage:unclear`; status unchanged |

- The whole file is validated before anything changes. An element with an unknown verdict or key, a missing key, an `open` with neither rewrites nor `duplicate_of`, a rewrite without title or description, a duplicate key, or a `cancelled` move the lifecycle refuses (for example an accepted task) is reported as an error and skipped; the other elements still apply.
- A task that already has a `triage:*` tag is reported as `skipped`, so re-running a file is safe.
- `--dry-run` prints the same table and errors as a real run and changes nothing.
- `--source` names who triaged (e.g. `triage batch WG-1215`) and appears in each comment as `Triage (<source>): ...`. Without it the comment reads `Triage: ...`.
- Output is a table (key, verdict, action, new keys or error). With `--json` the output is `{"applied": [...], "skipped": [...], "errors": [...]}`. The command exits 1 if any element errored.
- Each service call commits on its own, so an element that fails part way through keeps the steps before the failure; it is reported as an error.
- `TaskCreate` has no `category` field, so created tasks do not carry the original's category.

## Acting as an agent

`task claim --agent NAME` records the claim as `agent:NAME`. A report on that claim must come from the same
actor: `task result`, `task complete` and `task progress` take the same `--agent NAME` and act as `agent:NAME`,
so they match the holder. `task comment` takes `--agent NAME` too, so an agent's note is written as the agent.
Without `--agent`, the CLI acts as the human running it (`human:<user>`), and that is the holder of a plain
`task claim`. The variable `WORKGRAPH_AGENT` is the default for `--agent` on these five commands, so a
subagent sets it once and claims, comments and reports as the same actor. An agent running the CLI must set
it: a claim made without it belongs to the human, and the agent's MCP report on it is refused.

```sh
WORKGRAPH_AGENT=claude-code-haiku workgraph task claim WG-12
WORKGRAPH_AGENT=claude-code-haiku workgraph task progress WG-12 "half way" --percent 50
WORKGRAPH_AGENT=claude-code-haiku workgraph task result WG-12 succeeded -m "tests pass"
```

An empty `WORKGRAPH_AGENT` or `--agent ""` is no agent. A report by an actor other than the holder is
refused with `permission_denied` (exit 5). The message names the holder and the remedy: give both commands the
same `--agent <name>` (or `WORKGRAPH_AGENT`), or run as the holder without `--agent`. When the holder is a human
and the caller is an agent (an MCP session, for example), the message adds the recovery: the human runs
`workgraph task release REF`, then the agent claims the task as itself.

## Updating acceptance criteria

`task update REF` takes two repeatable options for the acceptance criteria:

- `-c/--criterion TEXT` replaces the whole list with exactly the values given. `-c "a" -c "b"` leaves the task with those two criteria.
- `--add-criterion TEXT` appends to the task's current criteria. The task is read first, and the update sends the full list: the existing criteria in order, then the added ones.

The two options cannot be combined; giving both is a usage error (exit `2`). `--add-criterion` needs a single REF, so it is refused with `--tag`; use `-c` to set one list on several tasks at once.

## Setting or clearing the parent

`task update REF --parent REF` sets or changes a task's parent, and `--clear-parent` removes it. Both take the
same references as `task create --parent` (a key such as `WG-12` or a UUID, in the task's own workspace). A
nonexistent parent, a parent in another workspace, and a parent that would close a cycle in the parent chain are
refused; the cycle error names the task and the parent that would close the loop. Giving `--parent` and `--clear-parent` together is
refused as a validation error. The change is recorded in the task's history.

```sh
workgraph task update WG-12 --parent WG-3
workgraph task update WG-12 --clear-parent
```

## Showing several tasks

`task show REF [REF ...]` accepts any number of refs. A single ref prints and returns exactly what it always did. With several refs, the tasks are shown in the order given, each opened through the same app session. With `--json` the output is `{"items": [...], "errors": [...]}`: each item is the same object a single `show` returns, and `errors` lists `{"ref", "error"}` for each ref that failed (`error` is the usual `{"code","message","details"}` object). An unknown ref does not stop the others: they are still printed, the failures are reported (on stderr in human output), and the command exits with the first failure's code (`4` for a not-found ref).

## Examples

```sh
workgraph task create "Fix crash" --description @notes.md -c "no crash on expiry" -P high --ready -r api -t bug
workgraph task list --status ready --priority high --repo api --search "token" --sort priority --asc
workgraph --json task show WG-12
workgraph --json task show WG-12 WG-13 WG-14
workgraph task update WG-12 --status blocked --reason "waiting for infra" --expected-version 4
workgraph task create "Add token expiry" --file src/auth/token.rs:refresh --file docs/auth.md
workgraph task update WG-12 --add-file src/auth/session.rs --expected-version 5
workgraph task update WG-12 --add-criterion "no token leaks in logs"
workgraph task update WG-12 --category bug_fix
workgraph task list --file src/auth/token.rs
workgraph --json task list --count --status ready   # {"count": N}, no paging
workgraph --json task list --count --by status                 # {"count": N, "by": "status", "counts": {...}}
workgraph task depend WG-13 WG-12
workgraph task promote-ready --tag sprint-42 --dry-run
workgraph task promote-ready --all --dry-run
workgraph task accept WG-12 --manual --reason "reviewed" --promote-dependents
workgraph task bulk-update WG-1 WG-2 WG-3 --add-tag sprint-42
workgraph git sync --full
workgraph git changes WG-12
workgraph analytics query execution_duration --by provider --by model --since 2026-09-01
workgraph analytics export facts.parquet --format parquet --dataset task_facts
workgraph automation preview --rule "tag bugs" --task WG-12
workgraph classify evaluate --provider ollama --model qwen2.5:7b-instruct
workgraph verify run WG-12 --tier fast
```

All commands are single-line and work unchanged in PowerShell, bash, zsh and Nushell.

## UI open

`workgraph ui open [PAGE]` opens a page of the web UI in the default browser. `PAGE` is the UI path with its
query string; leading slashes are ignored and no page means the home page (`/`). If no server answers on the
configured host and port, the command starts `workgraph serve` as a detached background process (logging to
`serve-detached.log` in the log directory), waits up to `--timeout` seconds (default 20) for it to answer, and
then opens the page. Pass `--no-start` to fail instead of starting a server, `--print` to print the URL without
opening a browser, and `--url` to target another base URL (a server given by `--url` is never started).

```sh
workgraph ui open
workgraph ui open decisions
workgraph ui open "tasks/WG-12" --no-start
workgraph ui open graph --print --json   # {"url": "...", "started": false}
```

## The daemon

One long-running `workgraph serve` process serves every Claude session on the machine (WG-5702).

```sh
workgraph serve --ensure               # start the daemon if nothing answers, then return
workgraph serve --restart              # stop the running daemon and start one from this binary
workgraph serve --ensure --passive     # the form the SessionStart hook runs: silent, always exits 0
```

`--ensure` probes `/api/v1/health` on the configured host and port. When nothing answers it starts
`workgraph serve` detached, with the same start `ui open` uses, and waits up to 20 seconds for it to answer; it
prints the status (`running` or `started`), the base URL, and the process id and `version` (as the health endpoint reports them) of a server it started. Two
invocations that race leave one server: each takes an exclusive lock on `serve.ensure.lock` in the data
directory around its probe and start, so the second waits, then finds the first one answering.

`--restart` writes a stop-request file (`serve.stop`) into the data directory. The running daemon polls for
it, removes it and shuts down gracefully (its worker and HTTP listeners stop as they do on Ctrl+C). The command
waits up to 60 seconds for the daemon to stop answering, then starts one from the binary it was run from, and
prints the new process id and the `version` the health endpoint answers. A daemon that predates this command
does not poll the file; the restart then fails after 60 seconds and says so, and that daemon must be stopped by
hand once.

The SessionStart hook installed by `workgraph claude install` runs `serve --ensure --passive`, and `claude install`
also writes a per-user logon autostart file (Windows: `workgraph-serve.cmd` in the Startup folder) that runs the same
command at logon. `workgraph claude uninstall` removes both. See [claude-code.md](claude-code.md#the-daemon).

## UI screenshots

`workgraph ui screenshot PAGE -o FILE.png` loads a page of the web UI served by `workgraph serve` in a
headless browser and writes a PNG. `PAGE` is the UI path with its query string, so any filtered view
can be captured:

```sh
workgraph ui screenshot "graph?repo=rho&linked=1" -o rho-graph.png --width 2400 --height 1500 --scale 2
workgraph ui screenshot tasks/WG-12 -o wg-12.png
workgraph ui screenshot tasks -o tasks-phone.png --mobile --width 390 --height 844 --scale 3 --theme dark
```

`--mobile` emulates a touch phone (mobile viewport, touch input) and `--theme light|dark` emulates the
system colour scheme, so the phone layout and both themes can be checked without a device.

No browser is bundled: Chrome, Edge or Chromium is found on `PATH` or in its standard install location,
or named with `--browser` / `WORKGRAPH_BROWSER`. The capture waits until nothing on the page is marked
`aria-busy` and, for pages that load their own data, until that data has rendered (`--wait-for SELECTOR`
overrides this), then `--settle` seconds. The server address comes from the config unless `--url` is given.

The graph page reads its filters from the URL: `project`, `repo`, `open=1` (hide accepted and cancelled
tasks), `linked=1` (only tasks with a dependency, parent or relation edge) and `relations=0`. Tasks with no
dependency or parent edge are laid out in a grid below the dependency layers.

## Heavy-slot queue (`slot`)

The machine-wide queue behind the rule "one heavy job at a time". Builds, test runs and app runs
(a *kind* of slot, `heavy` by default) join a first-in-first-out queue and are started in turn,
instead of each agent polling for running processes and giving up. A kind has a capacity (1 unless
`slot capacity` says otherwise): that many callers hold the slot at once. The queue is a set of
files under `slots/` in the data directory, changed under a lock, so it works across every
`workgraph` process and session on the machine and needs no running daemon.

### Running work: `slot run`

`slot run [--kind K] [--task KEY] [--label TEXT] [--priority P] [--timeout SECS] [--ttl SECS] -- CMD ARGS...` is the
normal way. It waits for its turn, runs the command, forwards its output, and gives the slot back
when the command exits, however it exits. The command and everything it starts run in a Job Object
(a process group elsewhere), so when `slot run` itself dies the whole tree dies and the lease frees;
processes a command leaves behind after it exits end with it. The exit code is the command's. The
label defaults to the command line. While the command runs, `run` heartbeats the lease every few
seconds and reports the tree's CPU time and output with each beat; `--ttl` (default 60) is how long
a lease survives without a heartbeat. `--timeout` cancels the ticket and exits 3 (resource busy)
when the wait passes it.

The program is resolved the way the caller's shell resolves it: the first match on the caller's
`PATH`, with `PATHEXT` on Windows, before anything starts. It is not handed to Windows as a bare name,
because `CreateProcess` searches `C:\Windows\System32` before `PATH`, and a bare `bash` would start
WSL's `bash.exe` even from Git Bash. `slot run` prints the resolved path when the command starts
(`workgraph slot: 'bash' runs C:\Program Files\Git\usr\bin\bash.exe`), and `slot status` shows it
on the holder as `runs <path>`. A name with a directory part is used as given, and a name found
nowhere fails before the command starts.

**Agents: run `slot run` in the background and watch it.** An agent's tool call is killed after
about ten minutes, and a queue can be longer than that. Start `slot run` as a background job (with
the tool's background option), read its output when it ends, and do not block one call on a long
wait. If a call is killed anyway, run the same `slot run --task KEY ...` again: a ticket that is no
longer polled keeps its place for 15 minutes, and a new request for the same task key takes that
ticket back, with its original position, instead of joining at the back. Always pass `--task`.

### Nested calls

`slot run` gives its command the lease in the environment variable `WORKGRAPH_SLOT_LEASE`. A
`slot run` or `slot acquire` that finds a *held* lease of its own kind in that variable runs at once
and queues for nothing, so a script under `slot run` can call `slot run` (or a tool that does)
without deadlocking on its own slot. The variable of a released or expired lease, or of another
kind, is ignored. Do not wait for a Workgraph job (`workgraph stack verify`, verification runs)
from inside a `slot run`: those jobs run in the daemon, which takes the same slot, and would queue
behind the very command waiting for them.

### Priority: an owner job goes ahead of the queue

`--priority owner|normal|background` (default `normal`) sets where a waiting caller stands. The queue is granted
in priority order, then in arrival order: when the slot frees, the first waiter of the highest priority
that is waiting is granted it. An `owner` request therefore goes ahead of every waiting `normal` or
`background` request, and `background` waits behind them. Priority never takes the slot from a holder: a
running job is not interrupted, and a higher-priority arrival waits only for the current holder. `slot
status` shows each waiter's priority, and the priority is written to the history of finished leases and
to the metric source (`workgraph slot (released, normal priority)`) when the lease names a task. Any other
word is refused.

### Holding without a command: `slot acquire` and `slot release`

Use these only where `slot run` with a script cannot work (a sequence of separate tool calls that
must share one hold). `slot acquire [--kind K] [--task KEY] [--label TEXT] [--priority P] [--timeout SECS] [--ttl SECS] [--owner-pid PID]`
waits for its turn, starts a small background holder process (`slot hold`) that owns the lease and
heartbeats it, and prints the lease id (for example `heavy-12`; `--json` prints the lease and the time
waited). The lease lives exactly as long as that holder process: it does not depend on the agent
that asked for it being in a call or thinking, and a holder that is killed stops heartbeating, so the
lease expires within a minute and the next waiter starts. The holder ends, and releases, when
`slot release LEASE` runs, when `--ttl` seconds (default 3600) have passed, or when the process
`--owner-pid` names ends. Export `WORKGRAPH_SLOT_LEASE=<lease>` in the shell that does the work so
that a later `slot run` there runs at once. A lease gone (released, expired, never issued) is
refused with exit 4. Inside a held slot, `acquire` prints `<lease>:nested`, which `release` and
`heartbeat` accept and ignore.

### Looking and configuring

- `slot heartbeat LEASE` keeps a lease alive and reports `held`, `waiting at position N` or `gone`.
- `slot status [--kind K]` shows, per kind, the capacity and hold limit, the holders and the
  waiting queue, each with its task key, label, priority, wait and hold time and the time left before its
  lease expires. A holder past the hold limit is marked `OVERDUE`. A held lease that has gone at
  least half its hold ttl without a heartbeat or poll is marked `STALE` with its idle time; it expires
  when that ttl runs out unless something renews it. A holder started by `slot run`
  also shows the resolved path of its program (`runs <path>`) and its command tree's CPU time and
  output (`cpu 412.5s (still 3.0s), output 18200 bytes (still 40.0s)`), with how long each has stood still, so a waiter can tell a slow build from a
  hung one. A waiting ticket nobody polls any more (its caller was killed) leaves the waiting queue
  at once and is not listed; it is kept for its grace so a rejoin by task key takes its place back,
  then dropped. A per-task summary of finished leases follows (count, total and longest wait, total and
  longest hold, longest hold first). `--json` returns the same document.
- `slot capacity [--kind K] [N] [--hold-limit SECS] [--idle-window SECS]` prints or sets the capacity,
  the hold limit of a kind (default 1800 s; 0 turns the overdue mark off) and the idle window (default
  120 s). The hold limit only marks: nothing is killed. Lowering the capacity never evicts a holder.
  The idle window is the hold ttl of a lease taken through the `slot_acquire` tool, which has no
  background holder: such a lease expires once it goes that long without a poll, and the next waiter
  starts. A lease from `slot acquire` or `slot run` is renewed by its holder process, not by this.

A waiting caller touches its ticket every second; a waiting ticket not touched for 30 seconds is
dropped from the waiting queue shown by `slot status`: it is never granted the slot, so a waiter that
died does not block or appear ahead of those behind it. Its ticket is kept for 15 minutes only so a
rejoin by task key takes its place back. A held lease not touched within its ttl expires and the next waiter
starts. `--kind` is 1 to 32 characters of `a-z`, `0-9`, `-` and `_`. A waiting `run` or `acquire`
prints its queue position and the holder to standard error.

### Time budgets start when the slot is granted

A test budget measures work, not queueing. `tools/check.py` re-runs itself under `workgraph slot run
--kind heavy` when the installed `workgraph` has `slot` (skip with `--no-slot`; `--task KEY` records
the wait and hold on a task), so its 120 s test budgets begin inside the granted slot. Another
repository's test script does the same by being started as `workgraph slot run -- scripts/test.sh`
(for Noema, the 60 s cap of `scripts/test.sh` then counts granted time only).

### Workgraph's own heavy jobs

Verification runs (the `verify` job and the verification an agent run ends with) and stack
integration and verification take the same `heavy` slot before they start and give it back when
they finish, so they never overlap an agent's holder. A job inside another job's slot takes no
second ticket.

### Wait and hold times

When a lease ends (released, expired or abandoned) and its ticket named a task (`--task`), the wait
and hold time are recorded on that task as the numeric metrics `slot_wait_secs` and
`slot_hold_secs`, one round per lease (the round is the lease id), so `workgraph task metrics
series --metric 'slot_*' WG-12` shows them and the per-task summary of `slot status` sums them. A
task that cannot be written to (unknown key, no permission) only produces a warning. The same queue
is served by the `slot_status`, `slot_acquire` and `slot_release` MCP tools (see [MCP](mcp.md)).

## Oversight (`ps`)

`workgraph ps` lists the agent processes on this machine: the processes whose command line names a path under a `--root` (default `C:\dev`), and everything they started. Each row has its PID, age, CPU seconds, the CPU seconds used since the previous sample (`DELTA_S`), the idle time (seconds since the process last used CPU), the worktree it runs in, the task it belongs to and its command line. The oversight process itself and its own helpers are never listed.

The task of a process is read in this order: its GPU-lock entry (the task number in the entry's working directory or log path), else its worktree (a directory named `workgraph-wt-<n>` gives `WG-<n>`; any other directory or the branch checked out in it gives the task number in its name, a run of at least three digits, so `nyn-r10-5882` gives `WG-5882`), else the task of its nearest ancestor that has one, so a command started under a `gpu-run` shows that run's task. Console hosts and Windows system helpers (`conhost.exe`, `rundll32.exe` and similar) are hidden unless `--all` is given.

The sample also reads the GPU-lock queue (`--gpu-queue`, default `C:\dev\gpu-lock\queue`, one `key=value` file per caller written by `gpu-run.ps1`) and the free space of each fixed drive.

Problems flagged, each with a threshold flag:

| Kind | Raised when | Flag |
| --- | --- | --- |
| `idle` | an agent process and its whole process tree (descendants included) have used no CPU for `--idle-min` minutes (default 15). A wrapper shell whose child is busy is not flagged. A tree that holds a live GPU-lock waiter (a queue entry in state `waiting`) is not flagged either: queueing for the lock is expected, and `gpu-waiting` reports it once it has queued for `--queue-min`. A stuck tree is reported once, at its topmost agent process | `--idle-min` |
| `stdin-reader` | a command such as `cat > /dev/null` or `grep foo` reads standard input with no file or pipe to read (a heuristic on the command line) | none |
| `gpu-log-stale` | a GPU-lock holder's log has not grown for `--log-idle-min` minutes (default 15) and the holder's whole process tree has used no CPU for `--tree-idle-min` minutes (default 15); a holder whose tree is not among the observed processes is not flagged | `--log-idle-min`, `--tree-idle-min` |
| `gpu-waiting` | a GPU-lock waiter has queued for `--queue-min` minutes (default 30) | `--queue-min` |
| `low-disk` | a drive has less than `--min-free-gb` gigabytes free (default 10) | `--min-free-gb` |
| `cpu-saturated` | the whole machine's CPU has stayed at or above `--sat-pct` percent (default 95) for `--sat-min` minutes (default 5); the message names the top consumers by CPU used since the previous sample | `--sat-pct`, `--sat-min` |
| `cpu-hog` | a process busy at 50% of a core or more since the previous sample, and still so for `--hog-min` minutes (default 3), has a command line that is a bare busy loop (`while($true)`, `while(true)`, `for(;;)`, `while true; do`), wherever it runs. Only bare busy loops are hogs. A busy process outside the agent scope (its command line names no `--root` path and no agent shell is above it) is the user's own software, such as a browser, and is never a hog. Identical command lines are one problem with a count. A Windows system service is never a hog: a process whose parent is `services.exe`, or a known service such as `MsMpEng.exe` or `SearchIndexer.exe`. Workgraph's own `workgraph serve` and `workgraph mcp` processes are infrastructure and are treated the same way. Those still appear among `cpu-saturated`'s top consumers, marked `[system]`; other busy processes outside the agent scope are marked `[outside scope]` | `--hog-min` |

A GPU queue file whose process has gone is shown as `alive=false` and is not flagged. Idle time is kept in `oversight-tracks.json` in the data directory, so repeated calls measure it across calls; the first call sees every process as just active. The machine-wide CPU and the per-process CPU of every process are kept in `oversight-tracks.machine.json` beside it, so `cpu-saturated` and `cpu-hog` are judged from the second call on. The idle process is not counted as work.

`--watch` samples every `--interval` seconds (default 30) and prints one line per problem it has not reported before in that run, and nothing else. With `--json` each new problem is one JSON object per line. The same sample is served by the `oversight_ps` MCP tool and by `GET /api/v1/oversight`, and the web UI shows it on the Oversight page.

