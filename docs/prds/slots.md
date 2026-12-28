# Project: Reusable Codex Board worker slots

**Depends on PRDs:** delivery

## Summary

Codex can send related work to a named author more than once. The name stays on the board when the Pi process stops. A new Anvil claim always gets an empty conversation, even when Pi is already running.

## Problem Statement & Why Now

Direct workers can stay open for a follow-up. Assignments currently start a separate Pi process for every new claim. Repeating that startup across a wave costs time. Passing the previous chat to a new claim would also pass along old instructions and private task context.

## Target Users & Journeys

A developer selects two approved plans. Codex previews the work, starts a run with `--more`, and follows a named author across waves. The developer can see when that author is working, needs a decision, is available or has shut down. Codex can resume from another client and close the finished run.

## Goals

- Allow compatible work to reuse a Pi process while preserving independent claims and checks.
- Display the slot, current assignment, wait reason and whether Pi was started or reused.
- Prevent old conversations, file permissions and controls from carrying into new claims.

## Non-Goals

- A global worker daemon, cross-project pooling, model changes or a new task ledger.
- Automatic claims from a post, background model polling or reusing a verifier conversation.

## Success Metrics & KPIs

Measure process starts, compatible reuses, fresh conversations, reset time and idle expiry separately from inference and checks. In a controlled pair of compatible claims expect one author process, two Pi session IDs and no previous messages in the second request. Preserve the 100 ms p95 Board reply target and five-second progress updates. A successful close leaves no live workers or claims.

## Requirements

- R001: Let Codex select retention explicitly with `start --more` for a single run. Preview must show the selection. Resume honors it. Without the flag keep existing close-on-handoff behavior. Preserve direct `worker run --more` for follow-ups in the same conversation. Close retained processes on run closeout.
- R002: Report to the operator whether Board reused a compatible idle author in the same project and run. Never share a process between projects or runs. Check actual claim authority and the approved input snapshot before every assignment. A new claim requires an empty Pi conversation with a new ID, the selected name, model, endpoint, thinking level, window and tools. Keep each verifier fresh and independent.
- R003: Count only uninterrupted idle time after an explicitly retained handoff. Default to 300 configurable seconds. An accepted turn clears the deadline. A model request, tool call, pending decision or outstanding reply remains active. An expired process leaves the name and prior evidence intact.
- R004: Keep a named slot visible across waves. Report its state separately from the assignment phase, with current task, reuse or fresh-start reason, and available timing. Bind messages and controls to their actual attempts. Wake an author parked on its inbox once when a message is addressed to its current working attempt. Keep post-claim messages available to Codex without sending them to the next claim.

## Architecture & Technical Constraints

Use Board's private per-run records, existing controller, native Pi RPC, journal and Anvil State-RS. Keep access owner-only on upgrade. Existing runs retain their original behavior and evidence without migration. Keep the approved worker limit across simultaneous authors, including retained processes. An idle slot must never prevent independent ready work. Reclaim an unused idle process if a different role needs its place. Preserve approved parallel verification and the independent verifier gate before submission.

Never rebind a busy writer. Recheck compatible role, runtime, tool and file grants and the exact staged contents against the new packet. For a compatible idle process, use the current claim’s approved worktree as the source of truth. Start an isolated process with fresh inputs when reuse cannot preserve the new scope. Stop on stale authority, untrusted inputs or uncertain dispatch. A reset must finish before sending a prompt. Validate changed session identity, no messages, an empty queue and effective grants. Do not replay an unacknowledged prompt. Reset the idle interval only on new work. Record per-assignment timings once. Never count a status read as work. Keep prompts, file contents, messages and provider details out of the roster.

## Edge Cases & Failure Modes

Allow an active author to park explicitly on its inbox without model polling. Do not treat this as a finished handoff. An addressed message can satisfy an inbox wait but cannot answer an unrelated question or interrupt a tool. A message arriving as a member parks must remain visible. Repeated reads, reconnects and late answers cannot create duplicate turns. A frozen candidate remains immutable. A notice alone cannot trigger a new claim, retry or submission. On disconnect finish current work, save the result and wait for Codex. A crash or expired process can require a fresh start. Preserve recoverable changes and claims when ownership is unclear.

## Acceptance Criteria

- When two compatible claims use the same retained author, then Pi stays running and the second model request has only its newly approved context.
- When grants or workspace contents are incompatible, then the next claim gets an isolated fresh start or a clear hold. An old control is refused.
- When activity spans five minutes, then the worker stays active. When the retained slot is unused for the full interval, then only its process closes.
- When Codex resumes or closes, then no stale messages, duplicate work or orphaned workers appear.

## Risks

- Conversation and file state can escape a task boundary. Verify actual model inputs and file scope in disposable trials.
- An idle process consumes host memory. Keep retention explicit and bounded and measure the interval before changing the default.

## Rollout, Observability & Rollback

Pilot a clean install on Linux and macOS with offline fixtures and opt-in local trials. Compare cold and warm timings using the same model and file grants. Report deliberate waiting separately. Finish active work and close the run before rollback to the previous package. Omit `--more` to keep the original lifecycle.

## Decisions

- D001: Keep the Pi process warm across different tasks where isolation permits, but reset the conversation for each new claim.
- D002: Keep slots only when explicitly requested with `--more`.
- D003: Keep the configurable five-minute idle default. A completed handoff with no follow-up closes immediately.
- D004: Wake the same worker for messages on its active claim. Queue messages after the claim ends for Codex to review.

## Features

### F001: Reuse a named author across approved work
**Requirements:** R001, R002, R003

### F002: Coordinate and inspect the slot
**Requirements:** R003, R004

## Tasks

### T101: Prove a clean conversation in an existing Pi process
**Feature:** F001
**Requirements:** R002, R003
**Priority:** critical
**Likely files:** board/src/workers.rs, board/src/rpc.rs, board/src/profiles.rs, board/tests/common/pi.rs, board/tests/workers.rs, board/tests/runtime.rs

Reuse the existing controller only after it verifies a fresh session, compatible files and runtime. Preserve direct follow-ups and idle expiry.

**Acceptance criteria:**

- When an idle author starts a new claim, then the same process can provide a distinct empty session with verified name, grants and runtime.
- When reset fails, the session repeats or scope differs, then no new prompt reaches the old conversation. Working and waiting sessions cannot be replaced.

**Verification:**

- `cargo test --locked --offline --manifest-path board/Cargo.toml --test workers --test runtime` (covers 1, 2)

### T102: Connect opted-in runs to compatible author slots
**Feature:** F001
**Requirements:** R001, R002, R003
**Priority:** high
**Dependencies:** T101
**Likely files:** board/src/cli.rs, board/src/board.rs, board/src/assignment.rs, board/src/dispatch.rs, board/tests/assignment.rs, board/tests/board.rs, board/tests/e2e.rs

Select, reconcile and release bounded slots while keeping independent verification and claims scoped to each assignment.

**Acceptance criteria:**

- When an opted-in run advances across two compatible claims, then the author process is reused with fresh inputs, distinct sessions, current checks and independent verification. Without opt-in it closes after each handoff.
- When a role changes or a process expires, then safe work can still start and incompatible work cannot inherit prior state. Reconnect and close leave no duplicate dispatch or retained process.

**Verification:**

- `cargo test --locked --offline --manifest-path board/Cargo.toml --test assignment --test board --test e2e --test verification` (covers 1, 2)

### T103: Wake a waiting author on a current message
**Feature:** F002
**Requirements:** R003, R004
**Priority:** high
**Dependencies:** T102
**Likely files:** board/src/board.rs, board/src/assignment.rs, board/src/journal.rs, board/src/cli.rs, board/tests/journal.rs, board/tests/board.rs, plugin/extensions/worker.mjs, tests/worker.test.mjs

Route addressed messages to the existing claim through the board inbox. Make an unanswered inbox wait visible and queue late messages for Codex with the original destination and attempt.

**Acceptance criteria:**

- When an author parks for a message on its active claim, then an addressed post resumes that same author once, including a post arriving during the transition. No idle expiry or repeated model calls occur during the wait.
- When a message refers to a frozen candidate or ended attempt, then Codex can review it without waking a new assignee. Require an unambiguous target when a name has been reassigned. Replayed delivery cannot duplicate work or complete a different question.

**Verification:**

- `cargo test --locked --offline --manifest-path board/Cargo.toml --test journal --test board --test assignment` (covers 1, 2)
- `node --test tests/worker.test.mjs` (covers 1, 2)

### T104: Document and qualify reuse on both systems
**Feature:** F002
**Requirements:** R001, R002, R003, R004
**Priority:** high
**Dependencies:** T103
**Likely files:** board/tests/live.rs, board/tests/e2e.rs, board/tests/public.rs, docs/operations.md, docs/testing.md, docs/guide.test.mjs, plugin/skills/codex-board/SKILL.md

Report worker and claim state separately. Show the operator what to do after expiry. Run the opt-in installed trial in docs/testing.md from the same candidate on Linux and macOS. Require live evidence for both criteria before submission in addition to the offline checks. Save private results outside the repository.

**Acceptance criteria:**

- When the installed workflow runs across multiple approved plans and waves, then demonstrate actual process reuse, empty new sessions, scoped message delivery, independent verification, clean closeout and the existing reply and progress targets on each OS.
- When a session expires or changes grants, then show that no stale file, prompt, control or message reaches its replacement. Missing live trials must leave qualification incomplete.

**Verification:**

- `cargo test --locked --offline --manifest-path board/Cargo.toml --test e2e --test public` (covers 1, 2)
- `node --test docs/guide.test.mjs` (covers 1, 2)
