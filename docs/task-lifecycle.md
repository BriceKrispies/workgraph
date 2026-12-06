# Task lifecycle, verification and acceptance

## States

```mermaid
stateDiagram-v2
    [*] --> backlog
    [*] --> proposed: created by an agent (MCP), intake on
    proposed --> backlog: intake admit
    proposed --> ready: intake admit --ready
    proposed --> cancelled: intake merge / drop
    backlog --> ready
    backlog --> blocked
    ready --> claimed
    ready --> running
    ready --> blocked: dependency unsatisfied
    blocked --> ready: all dependencies accepted
    claimed --> running
    claimed --> ready: release / claim expiry
    running --> awaiting_verification: completion reported, checks configured
    running --> awaiting_review: completion reported, no checks
    claimed --> awaiting_review
    awaiting_verification --> awaiting_review: required checks passed
    awaiting_verification --> failed: required checks failed
    awaiting_review --> accepted: acceptance (automated or manual)
    awaiting_verification --> accepted: recorded manual acceptance
    awaiting_review --> ready: rejected
    running --> failed: attempt failed
    failed --> ready
    failed --> claimed: retry
    accepted --> ready: reopened
    backlog --> cancelled
    ready --> cancelled
    cancelled --> backlog: reopened
```

Transitions are validated by `core/policies/lifecycle.py`. Notable rules:

- **Agent-created tasks start as `proposed`.** With `tasks.intake_proposed` on (off by default; turn it on per installation), the MCP
  `task_create` tool inserts the task as `proposed`, `ready` included (intake is the owner's triage; see [Configuration](configuration.md)). A proposed task is not in `task ready`, the
  backlog or `task promote-ready`, and nothing moves a task into `proposed` later. `task intake`
  (and the MCP tool `task_intake`) lists the proposals per repository and admits one to `backlog`
  (or `ready`), merges it into an existing task (its description and criteria become a comment on
  the target, it is cancelled and linked as a duplicate) or drops it with a reason (cancelled).

- **Completion is a claim, not acceptance.** `task complete` / `task_complete` /
  `task_report_result succeeded` move a task to `awaiting_verification` (when checks apply) or
  `awaiting_review`. Only the acceptance service can enter `accepted`.
- Moving to `ready` with unaccepted dependencies lands in `blocked` (reason `dependencies`);
  accepting the last blocker returns dependents to `ready` and emits `task.became_ready`.
  Claiming or running a task with unaccepted dependencies is rejected.
- **Inside a stack, a sibling dependency is satisfied earlier.** When both tasks are items of the
  same active stack, the dependency counts as satisfied once its stack item is `ready`, `merged` or
  `verified` (integration-ready), without acceptance. Setting the item to any of those states
  promotes its blocked dependents; leaving them, or removing the item from the stack, blocks them
  again. Dependencies on tasks outside the stack keep the accepted-only rule. Every satisfaction
  check goes through `satisfied_dependencies` in `core/services/tasks.py`.
- **Inside a stack, children are verified together.** A stack child stays `awaiting_verification`
  while its item moves through the stack. When the stack passes full verification on the
  integration tip, each child moves to `awaiting_review`. A child ejected by bisection returns to
  `ready` with a comment, and its dependents in the stack wait in `pending` for a new attempt.
- Dependencies are workspace-wide (across projects and repositories); cycles in dependencies and
  in the parent hierarchy are rejected with the offending path.
- Claims are exclusive leases; an expired claim is released by maintenance.
- Reopening accepted or cancelled work emits `task.reopened` (counted by the quality metrics).
- Updates accept `expected_version` for optimistic concurrency (`version_conflict` on mismatch).
- Records are archived, never deleted.

Parent tasks show a rollup of descendants (`by_status`, accepted count, progress).

## Attempts

Attempt states: `queued -> preparing -> running -> verifying -> succeeded`, or `failed`,
`timed_out`, `cancelled`, `abandoned`. Attempts are never deleted; retries (`retry_of`),
reruns (`rerun_of`) and nested subagent attempts (`parent_attempt_id`) are linked.
After `execution.max_attempts_per_task` failures the task is tagged `needs-review`
(`task.escalated`) and the scheduler stops retrying it.

## Verification

Verification configurations are **trusted configuration**: only actors with `config:manage`
(humans by default) can create them, and commands are argument vectors (no shell; a shell
interpreter as executable needs `allow_shell: true`).

```sh
workgraph verify config ci --scope-type repository --scope api --check "{\"name\": \"tests\", \"kind\": \"test\", \"command\": [\"uv\", \"run\", \"pytest\", \"-q\"]}"
workgraph verify config integration --scope-type project --scope platform --check "{\"name\": \"contract\", \"kind\": \"integration\", \"command\": [\"python\", \"tools/contract.py\"], \"timeout_seconds\": 600}"
```

Scopes: `workspace`, `project`, `repository` (runs in that repository's checkout), `task`.
Check fields: `name`, `kind` (test, lint, typecheck, build, integration, custom), `command`,
`repository`, `timeout_seconds`, `required`, `env`, `parser` (auto, pytest, generic, cargo), `tier`
(`fast` or `full`, default `full`), `baseline` (`absolute` or `regression`, default `absolute`), `error_exit_codes` (a list of exit codes that
mean the check could not judge anything, default `[]`).

A run whose exit code is in `error_exit_codes` has status `error`, not `failed`: the check neither passed
nor found a regression. In a stack, an errored required check stops the verification (the stack returns
to `integrating` with a `stack.verification_errored` event) and nothing is bisected, ejected or passed.
An errored result is never reused as a base outcome. Use it for exits that mean the runner itself could
not start, for example `"error_exit_codes": [2]` for a tool that exits 2 when it cannot run.

`baseline` decides what a failure means on a stack. `absolute` requires the check to pass. `regression`
passes a failing check when each of its failure signatures also appears when the same check runs on the
stack's base, so a base that is already red does not block the stack. A regression check that times out,
or fails without any parsed signature, still fails. Regression mode needs a `parser` that yields
signatures (`cargo` or `pytest`).

The `parser` picks how failure signatures are extracted from a failed check's log. `cargo` reads
`cargo test` output across every test binary in the log: `test:<binary>::<test>` for each failed test
(`test:<test>` when no binary header precedes it), `binary:<binary>` for a test binary that exits with
`error: test failed` and had no failed test of its own, and `build:<crate>` for `error: could not
compile`. `pytest` and `generic` match pytest's `FAILED` lines and `error:`-style lines. `auto` uses
`cargo` signatures when the log has any, and otherwise falls back to pytest, then generic. Signatures
are read from the whole log, not only the last lines of output.

Tiers select checks by cost. `fast` checks (lint, format, type check) are the ones an agent is told
to run itself: they are listed as `agent_checks` in the execution manifest. `workgraph verify run
--tier fast` runs only those checks, and a run restricted to the fast tier cannot accept a task
while full-tier checks exist. A run without `--tier` runs every check, as before.

A run records the exact revision manifest under test, each check's exit code, duration, timeout,
log artifact, output excerpt and parsed failure signatures (e.g. `test:tests/test_api.py::test_login`).
Integration checks run in a scratch directory with `WORKGRAPH_MANIFEST` and
`WORKGRAPH_REPO_<NAME>_PATH` for every repository in the manifest.

```sh
workgraph verify run WG-12
workgraph verify failures --check "unit tests"
```

## Acceptance

- **Automated**: `workgraph task accept WG-12` requires that the latest verification run passed
  all required checks.
- **Manual**: `workgraph task accept WG-12 --manual --reason "reviewed the diff"` records an
  explicit decision by the actor (required for tasks with no automated checks).
- **Reject**: `workgraph task reject WG-12 --reason "..."` sends the work back to `ready`.
- **Auto-accept.** By default (`verification.auto_accept = true`), a task that is not part of a stack
  is accepted as soon as its full verification run passes all required checks, with the reason
  `verification.auto_accept`. A fast-tier-only run never accepts, and neither does a run with no
  required checks. Stack children and stack parents are handled by the stack (see below). Set the
  setting to `false` in [configuration](configuration.md) to keep acceptance a manual step.

Acceptance stores the accepted revision manifest and queues the final-change-surface computation.
Workgraph never merges, pushes or publishes accepted work, with one exception: accepting the parent
of a stack lands the stack (see below).

### Acceptance in stacks

- **Parent.** Once a stack's full verification passes, the parent task moves to `awaiting_review`
  (walking `ready` and `claimed` first if it was not already there), with the stack's passing run as
  its verification. A parent that cannot be claimed, for example because its own dependencies are
  unmet, stays where it is and the reason is recorded as `stack.parent_not_reviewable`.
- **Accepting the parent lands the stack.** `workgraph task accept WG-2` (automated) or
  `workgraph task accept WG-2 --manual --reason "..."` requires the stack to be `verified`; otherwise
  it is refused and nothing changes. A verified stack lands: each verified child is accepted
  (`mode` `automated`, linked to the stack's passing run), then the parent is accepted, and the stack
  becomes `landed`. The default branch moves to the verified integration tip. The details are in
  [Git](git.md#stack-landing).
- **Unverified children are released by the landing.** The verified integration tip does not contain
  a `pending`, `ready`, `conflict` or `ejected` child that has no merges on the branch, so landing
  takes those children out of the stack: each goes back to `ready` (when it was awaiting verification
  or review), gets a comment, and is no longer part of the stack. A child that is `pending` or `ready`
  at landing time is the exception: it became so after the verification was queued, so the landing is
  refused (`stale_verification`) and the stack integrates that child and verifies again before it lands. The parent and the verified children
  land without them. A child that still has merges on the integration branch (a partly merged conflict)
  refuses the landing, which names it; verify again or remove it first. The `stack.landed` event lists
  the released children.
- **The default branch moved.** If the default branch moved after the stack was cut, nothing lands
  and the call is refused with `landing: deferred`. The stack is rebuilt on the new head, verified
  again, and lands by itself once that verification passes.
- **Auto-accept.** By default (`stacks.auto_accept = true`), a stack lands as soon as it verifies, as an
  automated acceptance of the parent with the reason `stack.auto_accept`.
- **Rejecting the parent** (`task reject`) leaves the stack as it is and records `stack.parent_rejected`.
  Nothing lands.
- **Membership.** Children join and leave an active stack with `workgraph stack add PARENT TASK` and
  `workgraph stack remove PARENT TASK` (or the matching API routes and MCP tools, which need
  `stack:write`). A child can only join if all its repositories are part of the stack, and a child that
  is `merged` or `verified` on the integration branch cannot leave it.
- **A child on its own.** Accepting a child that is an item of an active stack accepts it as usual
  (automated, or `--manual --reason` as for any child) and removes it from the stack. If its commits
  were on the integration branch, the branch is rebuilt without them, its in-stack dependents go back
  to `pending`, and the remaining stack is verified again. Its change is not landed by the stack.

## Groups

A parent task can be a **group** (WG-6402): a task flagged with `metadata.group` that holds no work of its
own. Set it with `task create --group`, `task update --group` (`--no-group` clears it), the MCP `group`
argument of `task_create` and `task_update` (`true` sets it, `false` clears it), or convert every existing parent in a workspace with
`task group-convert [--dry-run]` with a scope (`--task`, `--tag`, `--project`, `--under`, or `--all`), which
lists what would convert, what would close at once and which parents were skipped because they hold work.

- **No work.** A group cannot be claimed, cannot get attempts, and cannot move to `ready`, `claimed`,
  `running`, an awaiting state or `failed`. Each refusal names the group. A group is `backlog` while open.
- **Derived status.** A group is `accepted` when every direct child is `accepted`, or `cancelled` with a
  reason (`metadata.cancelled_reason`). A group with no children is not derived. When a child reopens, the
  group that was accepted goes back to `backlog`. Clearing the group of an accepted group also returns it
  to `backlog`, unless the same update gives a status, so an ordinary task never stays accepted on its
  children's strength. Each derived move is a status event whose `extra` says
  it was derived, from the child count.
- **Dependents.** A task that depends on a group waits for the group like for any task, so it unblocks
  when the group is accepted.
- **Rollup.** `task show` marks a group and shows its rollup as `n/m accepted`.

## Tracked tasks

A task that mirrors a tracker issue (a Jira issue, see [design](design/tracker-sync.md)) has an
`external_items` row naming its connection. The tracker owns part of that task, and the rest stays
local.

- **Tracker-owned fields.** Title, description, acceptance criteria, priority, assignee, parent,
  archiving, and the status moves that accept, cancel or reopen the task are changed only by the
  tracker sync (`system:tracker-sync`). Any other actor gets `permission_denied` naming the fields.
  Removing a dependency that the sync created is refused the same way; adding local dependencies is
  allowed.
- **Still local.** Claims, releases, attempts, progress and result reports, comments, tags,
  repository links and local dependencies work on a tracked task as on any other.
- **Status from the issue.** A done issue accepts the task, with an acceptance row of mode `external`
  and reason `external:<connection>` and no verification run. A done issue whose resolution is in the
  connection's `cancelled_resolutions` (`Won't Do` and `Duplicate` by default) cancels it instead. An
  issue that leaves done reopens the task to `backlog` (`task.reopened`). An issue in progress does
  not move the task.
- **Acceptance belongs to the tracker.** `workgraph task accept` and `task accept --manual` are refused
  for a tracked task, and verification never auto-accepts one: a passing run leaves it at
  `awaiting_review`. Its dependents become ready when the issue reaches done, because accepted blockers
  satisfy dependencies.

Connections are configured in `[trackers.<name>]` (see [configuration](configuration.md)).
