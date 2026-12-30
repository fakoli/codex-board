# Test a release candidate

Use the same committed revision on Linux and macOS. Record its commit and
tool versions privately. Require the [platform prerequisites](../README.md#getting-started)
on each host. A missing, skipped or failed suite leaves the release unqualified.

## Offline checks

From the source root with locked dependencies already cached, run both suites.
Node skips the hidden marketplace directory during automatic test discovery.

```sh
cargo test --offline --locked --manifest-path board/Cargo.toml
node --test
node --test .agents/plugins/manifest.test.mjs
```

Use synthetic fixtures and temporary homes without accounts or inference.
Check the Rust controller, Pi extension, manifests and guides. Require the
native isolation probes to allow scoped work and reject access outside it.
Verify two fresh Codex clients discover exactly one enabled Board skill.
Exercise reinstall, upgrade and rollback from synthetic version fixtures.
Confirm that unknown files block replacement and removal. Preserve unrelated
plugins and private records.
Reject every stale, altered or author-issued verdict.
Check that a run without `--more` releases authors on handoff. In a retained
run, test an idle author yielding capacity and a parked author waking once.
Reject a reset with a repeated session ID, prior messages or pending input.

In one disposable checkout and registry, start two threads with synthetic
markers. Reject a duplicate start, invalid marker, mismatched pointer and
stale dispatch. Force equal initial display codes with synthetic inputs.
Confirm both remain distinct on reopen. Race the same task, then different
tasks that edit the same file. Only one author may run. The other run
cannot release or submit the claim. Check that a stalled or stale source
never presents old activity as live.

## Check the viewer

The offline suite uses an installed CLI, a disposable Anvil project and
simulated workers. It needs loopback access. For a focused rerun, use

```sh
cargo test --offline --locked --manifest-path board/Cargo.toml --test e2e
node --test tests/viewer.test.mjs
```

In a disposable offline project, hold the only task under a fixture claim.
Start its plan with `--jobs 2` and no `--more`. Check the installed skill's
update against `session_code` and `plans`. An empty `dispatched` list means
zero workers. Follow the link to the matching live tab, close the run and
release the fixture claim.

For the browser walk-through, get explicit operator opt-in before using
two real local Pi workers. Use a disposable registry and synthetic plans
with separate files. Ask one author to post a question to the other and
the other to answer it before asking Codex for a decision. Keep the
[read-only link and all evidence private](security.md#private-viewer).

1. Start both tasks together in Codex with `start --more`. Check the first
   update against the `start` result. Match the announcement `session_code`,
   every ID in `plans` in order and the number of entries in `dispatched`.
   Click the rendered **Open live dashboard** link and match the live tab
   to the update. Confirm `"$board" web` returns the same private `viewer_url`
   for the same active run.
2. Compare events, telemetry and Anvil rows with `messages --after 0`,
   `status` and the selected Anvil plans. Time a new post and a change in
   activity. Both should appear within five seconds in the foreground tab.
3. Filter by participant with the keyboard. Check both directions and
   the reply number. Confirm viewing sends no acknowledgement. Scroll up
   while a new post arrives, then choose Follow. Repeat at a phone width
   with reduced motion. Repeated samples should produce no extra motion.
4. Pause the run. The page should stay connected. Answer from Codex and
   resume. Check that stale readings are labeled if a source is unavailable.
5. Verify the checked commits, integrate them in the disposable project and
   compare completion with Anvil. After a successful close, confirm the old
   link stops working and `web` reports no active run.

## Check two threads with local Pi

After the offline checks pass, get separate operator opt-in. Use the
[same checkout procedure](operations.md#run-two-codex-threads-in-the-same-checkout)
in a disposable project and private registry. Keep all evidence private.

1. Start a different ready task in each thread using the same worker name.
   Check for two simultaneous Anvil claims and separate slots, messages,
   worktrees and questions. A third thread must be unable to read or steer
   either run. Check that the original thread can still reply.
2. Match the code and ordered plans in each tab to its CLI results. Recover a
   stopped viewer with `web`. The old key must fail and the other link must
   still work. Check that no raw thread marker or full digest reaches the browser.
3. In **each active run**, time at least 50 successful `messages --after 0`
   reads including CLI startup. Use the nearest-rank p95 and require at most
   100 ms per run. Every new event and change in foreground telemetry must
   appear within five seconds. Report misses and failures. Keep delayed work
   intact and record model time separately.
4. Require a fresh independent verifier for each candidate. Close one settled
   run while the other is working. Confirm its sibling can finish. Check
   both submissions in Anvil, then confirm no active claims, workers or
   listeners remain after the second close.

## Opt-in live trial

Run only with explicit permission for local inference and disposable Node
probes. Use disposable Git projects, a separate Codex home and a private test
registry. Keep all real work and personal accounts outside the trial.

Create a mode `0600` JSON file outside the checkout. Replace the example paths
and origin with approved local values. Use file references for credentials.
Never put a key in this file or pass one through the environment.

```json
{
  "trust_local": true,
  "allow_node_tests": true,
  "allow_model": ["anvil/llm.primary"],
  "anvil_origin": "https://router.example.invalid",
  "models_file": "/absolute/private/models.json"
}
```

For an explicitly selected loopback provider, omit `anvil_origin` and set its
`provider/model` in `allow_model`. Optional `pi` is an absolute executable path.
Allow more than five minutes for the real idle timeout and remaining work.

```sh
CODEX_BOARD_LIVE=1 CODEX_BOARD_LIVE_CONFIG=/absolute/private/trial.json \
  cargo test --release --locked --manifest-path board/Cargo.toml --test live -- --ignored --nocapture
```

The trial creates a private directory and prints its location. It runs a
new Codex home, Anvil state and Git repository there. The test driver acts
as owner **only in this disposable project**. It approves synthetic PRDs,
uses `--force` to plan a dependent fixture in advance, and integrates checked
commits into the fixture's default branch. The installed Board never approves
PRDs or merges branches.

A successful trial removes its scratch project after closing the workers,
checking for open claims and uninstalling the test plugin. Keep the three
private receipts with the candidate revision.

| Receipt | Evidence |
| --- | --- |
| `installed.json` | Platform, version and binary digest |
| `evidence.json` | Author processes, Pi sessions, transport, file conflict, decisions and reply measurements |
| `registry/live-idle.json` | Idle closure, pending question, fresh sessions and heartbeat gaps |

For Anvil, match each recorded request ID to the local router's successful
request for that session and intended tier. For another provider, check the
local server's request log against the trial. A model name alone cannot
establish where it ran. Never upload the receipts.

On failure, keep the printed directory private. Its `scratch` directory
contains the isolated `home`, `client`, `state`, `project` and `registry`.
Use those paths for HOME, CODEX_HOME, ANVIL_RS_HOME, `--project` and `--root`
respectively when [reconciling the run](operations.md#follow-and-recover-a-run).
Resolve outstanding questions and claims. Start a new qualification run
after recovery. Keep assisted results separate.

Require fresh installed evidence for every item on each platform. A green
offline suite alone leaves the candidate unqualified.

- Run two named workers across two approved plans. Leave an unselected plan
  untouched. In `evidence.json`, verify that `conflict` identifies the held
  task and its file owner. Even with a spare slot the overlapping task must
  stay unclaimed. Refill the released slot before an unrelated assignment
  ends. Hold dependencies until their code is present.
- With `start --more`, wake the parked author by attempt. Replay the post
  with its original request ID. Require one delivery and one peer exchange.
  Reconnect while a decision is pending. A post must leave it unanswered.
- Compare the corrected `alpha:T001` and the following `alpha:T002` in
  `evidence.json`. Require the same `sandbox_pid` and `controller_pid`,
  `process_reused` true on the second claim, a distinct `session_id` and
  a successful reset. Pi must confirm an empty conversation before dispatch.
  A late post to the earlier attempt must return `queued_for_codex`. The
  next author must see no prior messages.
- Check that `join:T001` gets a new process when its file grants change.
  Compare startup and reset times only for matching models and grants.
- Give a fresh verifier an incomplete change. Require an author correction,
  reject the earlier verdict and verify the new candidate independently.
  Confirm one submission and recheck completion in Anvil.
- Observe the default five-minute idle closure and a fresh conversation on role
  reuse. Keep active work and pending questions alive. Finish with no test
  workers or claims left active. Preserve interrupted work for reconciliation.

## Measure reply latency

The live trial includes two measurements. Collect at least **50 replies per
population** on each platform, including the first eligible invocation.

| Population | Start and stop |
| --- | --- |
| Installed CLI | Launch of `post`, `reply` or `ack` through receipt of the durable JSON acknowledgment. |
| Warm Pi tool | Nonwaiting `board_post`, `board_inbox` or `anvil_packet` request through the controller's reply. |

Use nearest-rank percentiles. Report count, p50, p95, maximum and misses for each
population. Both must meet **100 ms p95**. Flag each reply above 100 ms immediately
with its stage. Keep the work running. Show model time, Pi startup, session
reset, deliberate waits, tests and checks separately. Exclude them from
both measurements.
Require progress at least every five seconds during work. Distinguish a
heartbeat from the last real activity.

To check [diagnostics](operations.md#diagnose-a-slow-worker) in a disposable
run, inspect a pending question, an active request and a completed worker.
Check that a wait has its own stage. The default report must leave router
diagnostics disabled. Where authorized, compare `--anvil` with the matching
local request. Missing counts must stay unknown.

Store receipts privately. Share only [synthetic summaries](security.md).
