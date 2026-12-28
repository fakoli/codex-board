# Operate Codex Board

Use the installed Codex Board skill in the selected checkout. For direct commands,
`"$board"` is the executable from [Getting started](../README.md#getting-started).
Put `--project PATH` and `--root PATH` before a command to select a checkout
and owner-only registry explicitly. Keep both fixed when resuming work.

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

Start only the selected plans. Keep one active coordinator per project.
`start` runs the first scheduling pass. After each change, `resume` advances
ready assignments, verification and submission. A free slot can take new work
while unrelated workers continue.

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
By default each session closes when its work finishes. Use `worker run --more`
only when you expect a follow-up.

The five-minute idle timer starts after a run with `--more` finishes.
Starting another turn clears it. A long model response, a running check or
an unanswered question can outlast five minutes. Even a silent worker stays
active while it works. Another completed turn with `--more` starts a full
new interval. Checking status leaves the deadline unchanged.

Set `--idle-seconds` when defining or binding a worker to change the interval.
Close a retained session early with `worker close NAME SESSION_ID`. After
expiry the next run starts a fresh conversation with the same role and
workspace. Use `worker bind --fresh` with the complete new scope to replace
a stopped binding and keep the prior files.

Use `worker show NAME` to inspect a direct question or session ID. For a
direct worker, use `worker reply NAME QUESTION_ID BODY`. The session commands
`worker steer`, `worker follow` and `worker cancel` require the current session
ID. Use `worker history NAME` for closure reasons and `worker last NAME` for
the last successful handoff. Keep these results private.

## Follow and recover a run

| Command | When to use it |
| --- | --- |
| `status` | Inspect owners, phases, blockers, unanswered questions and next steps. |
| `messages --after 12` | Read events after the last sequence you saw. |
| `reply QUESTION_ID BODY` | Answer the current question. Use `ack SEQ` after reading an event. |
| `post NAME BODY --request-id ID` | Send a targeted message. Reuse the request ID for a retry. |
| `wait --timeout 5` | Wait briefly for a change. Give feedback every five seconds. |
| `pause` | Stop new dispatch while active phases finish. |
| `resume` | Advance one pass after checking the current state. |
| `retry api:T001 --feedback "Cover invalid inputs"` | Return requested changes to the author for correction. |
| `reverify api:T001` | Repeat an independent review after its blocker is resolved. |

Flag any Board reply over 100 ms immediately with the affected stage. Keep
work running. Report startup, model time, checks and deliberate waits separately.
In `status`, `timing.warm` counts automatic replies across attempts, including
a rejected candidate. `timing.handler_ms` covers command entry through the
journal operation. The [installed trial](testing.md#measure-reply-latency)
also times process startup. A delayed worker keeps its current assignment.
Check the last activity and its age alongside the heartbeat.

After a disconnect, active phases can finish. Further scheduling waits for
Codex. Open the same project and registry, inspect `status`, `messages` and
`worker list --all`, then compare them with the current Anvil claims. If a
writer or lease is uncertain, preserve its branch and worktree. Resolve
ownership in Anvil before releasing or retrying. Call `resume` for the next
pass and repeat after each change.

If a verifier returns malformed output, Board blocks the submission. Inspect
the reported reason and the frozen commit. Use `reverify` to request a new
independent assessment. A request for changes goes back to the author with
`retry`. Never edit a receipt or treat an informal message as approval.

A handoff needs a fresh verifier. A current pass permits the claim holder to
submit. Confirm completion in Anvil. The owner reviews and integrates the
change separately. Dependent work waits until the prerequisite code is on
its actual base. Use `close` once the run has settled.

## Diagnose a slow worker

```sh
"$board" diagnose api:T001
"$board" diagnose implementer
```

Use a qualified task ID for plan work and a name for a direct worker. Check
`phase`, `stage`, `stage_elapsed_ms` and `last_activity`. Compare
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

Pause dispatch if installation checks fail. Reconcile active work and claims,
then close the settled run and preserve its private registry and evidence.

```sh
"$board" uninstall
```

Use the same Codex home and installation registry. Removal unregisters the
managed plugin and marketplace and removes their package files. If ownership
or contents differ, inspect the conflict before trying again. Preserve
unrelated files and installations.

For an upgrade, install the chosen revision with the same home and registry.
The installer checks the registered version against its cached manifest and
refuses unexpected files. Use the new binary path from the installer.
For rollback, install from the previous trusted source revision using
[Getting started](../README.md#getting-started). Keep Anvil and Pi settings
intact. Check `doctor` and `status` in a fresh session before dispatching.
If the older version cannot read the saved state, retain it for recovery.
