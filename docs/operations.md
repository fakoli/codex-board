# Operate Codex Board

Use the installed Codex Board skill in the selected checkout. For direct commands,
`"$board"` is the executable from [Getting started](../README.md#getting-started).
Put `--project PATH` and `--root PATH` before a command to select a checkout
and owner-only registry explicitly. Keep both fixed when resuming work.

## Recover common blockers

| Symptom | Next step |
| --- | --- |
| Setup fails | Match the loaded skill to [one installation](getting-started.md). Check the selected alias in the Pi catalog and [preview the configuration](getting-started.md#choose-a-provider). Stop if isolation fails or the model is missing. |
| No ready tasks | Check `anvil-rs prd list` in this checkout. Confirm the intended revision is approved and planned. Inspect dependencies and active claims. If a prerequisite was submitted, check whether its commit has reached the task’s base. Preview again after the blocker clears. |
| Dashboard unavailable | Ask for `web` in the original Codex thread. Compare the session code and plans. If it still fails, use `status` and `messages` to follow progress. Never repeat `start` to get a link. |

## Select work

```sh
"$board" status
"$board" preview api client --jobs 2
```

Recover any open run first. Preview reads Anvil without taking a claim.
Check the approved plan revisions, owners, conflicts, files and checks.
Use qualified IDs such as `api:T001` and `client:T001` to distinguish tasks.
If the workspace or plan is missing, confirm the checkout and resolve it in
Anvil before proceeding. Board never initializes or approves plans.

```sh
"$board" start api client --jobs 2
```

Start only the selected plans. `start` runs the first scheduling pass. After
each change, `resume` advances ready assignments, verification and submission.
A free slot can take new work while unrelated workers continue.

By default each author closes on handoff. For related work, opt in to
keeping named authors available for this run. Check `more` in the preview
and use the same flag on `start`.

```sh
"$board" preview api client --jobs 2 --more
"$board" start api client --jobs 2 --more
```

`resume` honors the original selection. `close` releases retained processes.

### Run two Codex threads in the same checkout

Each thread can have one open run here. Preview each plan in its own thread.
After approval, run only the command in that thread's row.

| Codex thread | Preview | Start |
| --- | --- | --- |
| First | `"$board" preview api` | `"$board" start api` |
| Second | `"$board" preview client` | `"$board" start client` |

Codex supplies `CODEX_THREAD_ID` automatically. Match the ten hexadecimal
characters in `session_code` and the ordered `plans` from `start` to the browser
tab and page header. The code also identifies Codex on the map and in messages.
It stays the same for that thread in this checkout and private registry.
Each run has its own workers, messages and viewer. Anvil checks claims and
file conflicts across all runs, even when both use the same worker name.

Only the original thread can steer a run. Reopen it and use `"$board" status`
and `"$board" web` before advancing work with `"$board" resume`. Keep the
thread until you close the run. Deleting it can leave active claims without
a coordinator. A new thread cannot take them over.

A shell without a thread marker continues the existing `local` run for this
checkout. All such shells share that run. Direct `worker` commands still use
the checkout and worker name. Runtime settings remain shared by the registry.

## Watch the run

When you start a run with the Codex Board skill, the original private thread
shows the session code, all selected plans in order and how many workers
Board dispatched. Choose **Open live dashboard** on the machine running
Board. Each run gets a read-only viewer, including runs with `--more`.

The CLI returns JSON. Open the full `viewer_url` from `start`, including the
fragment. Count entries in `dispatched` for the initial worker count. A run
can start with zero workers even when `--jobs` allows more.

Board leaves the browser closed until you open the link. To recover the link
or restart a missing viewer without dispatching work, run

```sh
"$board" web
```

The page removes the access key from the address bar. Use the complete link
again after a reload. If `start` returns `viewer_error`, the run still exists.
Check `status` and try `web` again. Keep the [link and messages private](security.md#private-viewer).

| View | What to look for |
| --- | --- |
| Message flow | Filter up to 100 recent messages by participant. Large messages can shorten this view. The count of older messages includes those outside the window. Arrows show recorded directions. Moving dots mark new posts. A late post queued for Codex stays out of the next attempt. |
| Messages | Expand unanswered questions to see up to 20 of them. Scroll up to read, then choose Follow to jump to the newest post. Viewing never acknowledges or answers a message. |
| Worker activity | Compare the last actual activity with the heartbeat. A worker may be waiting for a decision. An idle author slot can coexist with active verification. |
| Anvil State | Inspect each selected plan, including unassigned tasks and their blockers. A handoff needs verification and submission. Anvil can mark a task done before its checked commit is integrated. |

During a disconnect or a delayed read, check the freshness of each source.
A stale value shows the last observation. An unavailable source has no
usable sample yet. Use `status` before deciding what to do next.

`pause` and idle expiry leave the viewer available. `resume` advances work and
recovers a missing viewer. Closing a tab only stops that tab from watching.
A successful `close` stops the viewer and invalidates its link. If Board
refuses to close, resolve the active work first.

## Choose a worker and verifier

Inspect `worker roles` and `worker list --all`. Each active assignment needs
a distinct worker name. Use `start` with `--brief PATH` to tailor a task.
Keep this owner-only JSON file outside the project.

```json
{
  "api:T001": {
    "name": "implementer",
    "options": {
      "context": ["src/lib.rs"],
      "thinking": "low",
      "context_window": 65536
    },
    "decisions": ["Preserve the public interface"],
    "review": {
      "profile": "reviewer",
      "focus": "Exercise invalid inputs",
      "context": ["tests/api.rs"]
    }
  }
}
```

Choose regular, committed context files and a supported thinking level and
window. A role may select only an approved model. Changing a pinned runtime
requires a separate private registry. Keep the old one to recover existing work.

### Reuse a name across projects

A role stores defaults in the registry. A binding scopes it to one project and
a set of committed inputs. A session holds one live conversation. For example,
run a read-only review in a Git project with a committed README.

```sh
"$board" worker capabilities
"$board" worker define reader "Read the public guide" --kind review --tools read
"$board" worker bind reader --context README.md
"$board" worker run reader "List any missing setup steps."
```

Define the role once. Bind it separately in each checkout. Use `--model`,
`--thinking`, `--context-window`, `--prompt` and `--tools` to narrow a binding.
Choose a window from 32,768 through the selected model's limit. List every
input with `--context` and each permitted output with `--write`. Editing an
existing file requires both. Files live in a private workspace. A direct run
leaves its changes there and takes no Anvil claim. Use the plan workflow
above for implementation, independent verification and submission.

Pass multiple bound name and message pairs to run workers concurrently.
Direct sessions close when work finishes. Use `worker run --more` for a
follow-up in the same conversation. Close it with `worker close NAME SESSION_ID`.
After expiry, the next direct run opens a fresh conversation in the same role
and workspace. Use `worker bind --fresh` with the complete new scope to replace
a stopped binding and keep the prior files.

Use `worker show NAME` to inspect a direct question or session ID. For a
direct worker, use `worker reply NAME QUESTION_ID BODY`. The session commands
`worker steer`, `worker follow` and `worker cancel` require the current session
ID. Use `worker history NAME` for closure reasons and `worker last NAME` for
the last successful handoff. Keep these results private.

### Retain author slots across claims

With `start --more`, two tasks assigned the same name in the same project
and run can share one Pi process. The role, prompt, model, tools, file grants
and staged files must match. Board starts a new process for incompatible
inputs. Every claim opens an empty conversation with a new ID. Each candidate
gets a fresh, independent verifier.

The five-minute idle timer starts after a retained turn or handoff. Set
`--idle-seconds` on the role definition to change the 300-second default.
A direct binding can also set its own interval. An accepted turn clears the
deadline. Model requests, tool calls, unanswered questions and parked inboxes
can run longer than five minutes. Reading status never extends the interval.
Board can release an idle author sooner to free a place under `--jobs`.

## Follow and recover a run

| Command | When to use it |
| --- | --- |
| `status` | Inspect owners, phases, blockers, unanswered questions and next steps. |
| `messages --after 12` | Read events after the last sequence you saw. |
| `reply QUESTION_ID BODY` | Answer the current question. Use `ack SEQ` after reading an event. |
| `post NAME BODY --attempt ATTEMPT --request-id ID` | Send a targeted message. Reuse the request ID for a retry. |
| `wait --timeout 5` | Wait briefly for a change. Give feedback every five seconds. |
| `pause` | Stop new dispatch while active phases finish. |
| `resume` | Advance one pass after checking the current state. |
| `retry api:T001 --feedback "Cover invalid inputs"` | Return requested changes to the author for correction. |
| `reverify api:T001` | Repeat an independent review after its blocker is resolved. |

In `status`, look at `tasks` for each assignment's `phase` and `next_step`.
For a retained author, check `slots.NAME.status` separately. The process can
be idle while its candidate is being verified. `reason` explains a start or
closure. Look for `process_reused` and `timings` once the session starts.
An idle slot shows its deadline in `idle_until`.

When an author calls `board_inbox({"park":true})`, the task shows `parked`.
Copy its `attempt` from the task or slot into the command below. An explicit
attempt is required after the name has been reassigned.

```sh
"$board" post implementer "The sample is ready" --attempt ATTEMPT --request-id sample-1
```

A matching post wakes the same author once. A pending decision still needs
`reply QUESTION_ID BODY`. A peer answers with `reply_to` set to the question
ID. After handoff, look in `messages` for `queued_for_codex` and
`original_attempt`. The next claim never receives that message. A post alone
cannot start work, retry a claim or authorize submission.

Flag any Board reply over 100 ms immediately with the affected stage. Keep
work running. Report startup, model time, checks and deliberate waits separately.
In `status`, `timing.warm` counts automatic replies across attempts, including
a rejected candidate. `timing.handler_ms` covers command entry through the
journal operation. The [installed trial](testing.md#measure-reply-latency)
also times process startup. A delayed worker keeps its current assignment.
Check the last activity and its age alongside the heartbeat.

After a disconnect, active phases can finish. Scheduling waits for
the original Codex thread. In the same checkout and registry, compare
`status`, `messages` and `worker list --all` with current Anvil claims.
If a writer or lease is uncertain, preserve its branch and worktree.
Resolve ownership in Anvil before releasing or retrying. Call `resume`
for the next pass and repeat after each change.

If a verifier returns malformed output, Board blocks the submission. Inspect
the reported reason and the frozen commit. Use `reverify` to request a new
independent assessment. A request for changes goes back to the author with
`retry`. Never edit a receipt or treat an informal message as approval.

A handoff needs a fresh verifier. A current pass permits the claim holder to
submit. Confirm completion in Anvil. The owner reviews and integrates the
change separately. Dependent work waits until the prerequisite code is on
its actual base. Use `close` once the run has settled.

If `reason` is `idle_timeout`, the name and evidence remain available.
Compare `status` with Anvil. Use `resume` for ready work or `close` if done.
The next claim uses a new Pi process and the newly approved workspace.

## Diagnose a slow worker

```sh
"$board" diagnose api:T001
"$board" diagnose implementer
```

Use a qualified task ID for plan work and a name for a direct worker. Check
`phase`, `stage`, `stage_elapsed_ms` and `last_activity`. On a parked task,
`waiting_for_message` means the author is waiting for a targeted post. Compare
`activity_age_ms` with `heartbeat_age_ms`. A heartbeat proves the controller
is reporting, even when Pi is waiting. Follow `notice` and `guidance`. Preserve
the assignment, model and evidence. Use `wait --timeout 2` between plan updates
during diagnosis. Stage totals in `timings_ms` can overlap.

For one [authorized local lookup](security.md#what-leaves-the-machine), run
`"$board" diagnose api:T001 --anvil`. Compare `router.admission_wait_ms` with
request duration and time since the last upstream activity. Label estimated
token counts separately. Missing values and `null` mean unknown. For a closed
worker, `slowest_matched` describes the slowest matching request in the
returned history. Check `truncated` for incomplete history and `limit_reached`
for a model output limit.

| Signal | Action |
| --- | --- |
| Waiting for Codex or a peer | Answer the question or message the peer. |
| Checks running | Inspect progress and let checks finish. |
| Admission queued | Hold new assignments and keep the request. |
| Long streaming | Keep it running. Narrow the next brief if output is long. |
| Quiet or unknown telemetry | Check heartbeat and the matching request. Missing data alone cannot prove a stall. |
| Late heartbeat | Check the controller and preserve the assignment. |

## Rollback and removal

Before changing either copy, stop dispatch and check all open threads.
Reconcile claims and active workers, then close settled runs from their
original threads. Check the installation and catalog for local edits. Stop
on a conflict, an unexpected path or uncertain ownership. Preserve other
plugins, settings and [private run data](security.md#private-state-and-retention).

**Refresh the Git marketplace.** On a clean catalog, refresh only the named
marketplace. Check its Board source and pinned revision before adding Board
again. Stop if the upgrade reports errors.

```sh
codex plugin marketplace upgrade fakoli-agent-plugins --json
codex plugin add codex-board@fakoli-agent-plugins --json
```

Confirm `git -C "$root" rev-parse HEAD` at the new `installedPath` matches
the reviewed pin. Follow the [locked build](getting-started.md#marketplace-copy)
again. Check `doctor` and `status` in a fresh session before dispatching.
If the revision is unexpected, leave work paused until the catalog owner
restores a trusted pin.

**Git marketplace.** To remove only Board, run

```sh
codex plugin remove codex-board@fakoli-agent-plugins
```

Keep the shared marketplace registered.

**Standalone.** Use the installed executable to remove its local marketplace.

```sh
"$board" uninstall
```

Use the same Codex home and installation registry. Removal unregisters the
managed plugin and marketplace and removes their package files. If ownership
or contents differ, inspect the conflict before trying again. Preserve
unrelated files and installations.

For a standalone upgrade, install the chosen revision with the same home and registry.
The installer checks the registered version against its cached manifest and
refuses unexpected files. Use the new binary path from the installer.
Before a rollback to a version without thread support, close each run from
its own thread. Then install the previous trusted source revision using
[Getting started](../README.md#getting-started). Keep Anvil and Pi settings
intact. Check `doctor` and `status` in a fresh session before dispatching.
If the older version cannot read the saved state, retain it for recovery.
