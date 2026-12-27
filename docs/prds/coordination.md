# Project: Codex Board coordination

## Summary

A developer selects approved Anvil State-RS plans in Codex. The board shows what each worker can do, who holds each claim and which decision would unblock work. One conversation can follow several PRDs in the same project.

## Problem Statement

Task numbers repeat across PRDs. A list of running sessions alone loses the connection between a question, a claim and the code it concerns. Waiting for the last member of a wave wastes openings for unrelated work.

## Target Users & Journeys

As a project owner, I want to preview two plans without changing either. As a coordinator, I want to fill the next free slot immediately and recover messages after a disconnect. As a worker, I want to send a teammate an interface decision without asking the coordinator to copy it.

## Goals

- Display selected work and current ownership.
- Keep independent work moving across PRDs while respecting prerequisites, overlapping files and review.
- Resume conversations without repeating a claim, a reply or a submission.

## Non-Goals

- Replacing Anvil's task ledger or approving work on the owner's behalf.
- Running a hosted messaging service or requiring another application.
- Executing a second project's work through the current board.

## Requirements

- R001: Inspect the exact checkout with the Anvil State-RS CLI. Preview fully qualified tasks, holders, blockers, check requirements and next steps. Reject missing, stale, unapproved or unplanned selections and never initialize a project implicitly.
- R002: Schedule eligible tasks fairly across selected PRDs up to a positive worker limit. Reconsider after each claim refusal, result, blocker, release, dependency or review change. Check the prerequisite code is available on the actual base. Distinguish an offer from an acquired lease.
- R003: Keep ordered task conversations with direct peer messages, progress, questions, targeted replies, decisions and evidence references. Expose a compact board, unread events and a bounded wait for changes. Only the active coordinator dispatches. On disconnect, finish current assignments and save their output. Resume after reconciling Anvil and any surviving writers.

## Success Metrics & KPIs

In every acceptance run, require zero out-of-scope claims, zero duplicate deliveries after replay, and assignment of independent ready work on the first eligible scheduling pass. A blocked task must never delay a ready sibling on a free slot.

## Architecture & Technical Constraints

Check the Anvil State-RS CLI 0.1.0 contract before preview or claim. Require structured status, PRD, list, show, claim, packet, release, check-only and submit capabilities. Reject incompatible contracts before mutation. Anvil alone owns eligibility, lease generation, conflicts, worktree custody, checks and completion. Keep a private local journal outside the checkout for coordination only. Restrict access to its owner and preserve historical records on upgrade. Refuse unknown formats before writing. Bind events to project, run, PRD revision, qualified task and attempt. Derive the sender and authorized recipients from the worker binding. Keep read positions distinct from durable messages. Never interpret message text as permission to take a claim, change scope or accept work.

## Edge Cases & Failure Modes

After submission the owner or an authorized delivery process integrates changes outside the board. Resume dispatch once the actual claim base contains the verified prerequisite commits. Check Git ancestry before editing and recheck the claimed checkout. If a squash or rewrite obscures ancestry, hold the task for explicit reconciliation. In the disposable exercise, the test driver integrates the verified branches into its own default branch.

If a claim loses a race, refresh and try other eligible work. On an expired claim with a possible live writer, preserve the work and report the conflict. Reject a stale reply to a reassigned task. Escalate unanswered peer questions without endlessly waking idle sessions. Treat a missing dependency tip as a blocker even if its task is done.

## Acceptance Criteria

- A preview of two plans containing T001 identifies two distinct tasks. Neither the Anvil event sequence nor active claims change.
- A third plan stays blocked until both prerequisites finish and their changes are available. Unselected work never starts.
- A duplicated post and an interrupted wait preserve one logical message. A second coordinator cannot dispatch the same task.

## Risks

- A locally cached state can be stale. Re-read Anvil before every ownership change.
- An unrestricted group feed can leak context. Restrict delivery to the selected run and intended participants.

## Rollout, Observability & Rollback

Pilot the scheduler with synthetic projects before enabling writers. Watch held leases, ready work, unanswered questions and retry counts. On a mismatch, disable dispatch, preserve the journal and inspect the authoritative claims before resuming.

## Features

### F001: Read and act through Anvil
**Requirements:** R001

### F002: Schedule independent work
**Requirements:** R002

### F003: Communicate and recover
**Requirements:** R003

## Tasks

### T001: Bind the board to an existing Anvil project
**Feature:** F001
**Requirements:** R001
**Likely files:** plugin/scripts/anvil.py, tests/test_anvil.py

Map State-RS project, revision, packet, claim, progress, check-only, release and submit operations to bounded requests. Keep all mutations separate from inspection.

**Acceptance criteria:**

- A real disposable project demonstrates read-only discovery and scoped claim ownership. Incompatible clients and missing, unapproved, stale, unplanned or unknown selections fail without mutation.

**Verification:**

- `python3 -m unittest discover -s tests -p test_anvil.py` (covers 1)

### T002: Persist conversations and coordinator custody
**Feature:** F003
**Requirements:** R003
**Likely files:** plugin/scripts/journal.py, tests/test_journal.py

Keep ordered, addressed posts, requests and matching replies under a private run identity. Track the coordinator, outstanding work and durable recovery position.

**Acceptance criteria:**

- Reopen, duplicate delivery, competing coordinators, cross-project reads, a late reply and a dropped connection preserve the intended audience and exactly one logical effect.

**Verification:**

- `python3 -m unittest discover -s tests -p test_journal.py` (covers 1)

### T003: Schedule across plans without a wave barrier
**Feature:** F002
**Requirements:** R002
**Dependencies:** T001, T002
**Likely files:** plugin/scripts/scheduler.py, tests/test_scheduler.py

Use qualified identities, current approvals, task dependencies, PRD prerequisites, conflict groups, file sets, occupied slots and Git ancestry to propose independent assignments.

**Acceptance criteria:**

- A deterministic timeline covers duplicate short IDs, bounded concurrency, claim races, overlapping targets, stale bases and immediate refill while a slow worker is still busy.

**Verification:**

- `python3 -m unittest discover -s tests -p test_scheduler.py` (covers 1)
