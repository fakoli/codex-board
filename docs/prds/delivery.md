# Project: Codex Board verified delivery

## Summary

A developer tells Codex which Anvil plans to build. Codex assigns the work, keeps a board in the conversation and calls a fresh Pi verifier for each candidate. The developer can follow progress, answer questions and recover a run from another Codex session.

## Prerequisites

- workers
- coordination

## Problem Statement

A worker saying it finished cannot establish that the change meets the PRD. A passing submission can complete an Anvil task immediately. The independent decision must therefore precede submission, even across a restart.

## Target Users & Journeys

As a developer, I want to say which plans to build once and see who is waiting on whom. As a verifier, I need the requirements, candidate and tools to test a change independently. As a maintainer, I need a repeatable release check that works without access to the original developer's machine.

## Goals

- Allow one Codex session to drive approved work across several plans with a single installation.
- Prevent submission of unchecked, changed or rejected work.
- Report the difference between a worker handoff, a verified submission, an Anvil completion and an integrated change.

## Non-Goals

- Publishing branches or merging code on the owner's behalf.
- Running a background scheduler while the coordinator is absent.
- Changing Anvil's completion rules for other clients.

## Requirements

- R001: Start or resume an explicitly selected run through one Codex skill. Have each named Pi worker acquire its own qualified claim and work packet, edit only authorized files in isolation, exchange addressed messages, run planned checks without completing the task and freeze a candidate. Show active owners, blocking decisions and what happens next.
- R002: Use an independently configured fresh Pi verifier for every candidate. Codex chooses and tailors a reusable profile to the work. Supply approved requirements, constraints, binding decisions, acceptance criteria, base and candidate revisions, relevant source, diff, permitted tools and planned checks. Withhold author chat, prior verdicts and peer discussion during first assessment.
- R003: Let the verifier run planned checks and write and execute extra tests with approved tools only in a disposable copy. Require criterion-level evidence and a pass, changes required or blocked decision. Only a matching pass allows the claim holder to submit through the board. On any change repeat verification. Recheck Anvil before recording completion.
- R004: Ship a single installable Codex plugin with a short setup path, status, recovery and uninstall instructions, a repeatable offline test and a separate opt-in live exercise. Explain the trust boundary, data retention and public reporting rules. Test from a clean installation and from a second coordinator session.

## Success Metrics & KPIs

For each release candidate, require all deterministic acceptance scenarios to pass on Linux and macOS, including 100% rejection of stale or author-issued verdicts. In a fresh live trial, observe at least two named workers, peer delivery, one independent verifier per submitted candidate, a resumed run, no duplicate submissions and no active test workers or claims after successful closeout.

## Architecture & Technical Constraints

Only the claim-bound controller may issue a final submission. Match the project, PRD revision, task, attempt, claim generation, frozen base, commit and tree, checks and verification scope. Enforce tool permissions outside prompts. Treat messages, source and test output as data. Keep test processes separate from the user's home, credentials and active checkout. Maintain compatibility with existing worker profiles without mutating another installation. Record concise private evidence and publish only synthetic examples. Hold a release until both platform suites, native isolation probes and fresh opt-in live trials have passed on the same candidate. A missing or skipped trial leaves the release unqualified.

## Edge Cases & Failure Modes

If a worker disconnects mid-write, preserve its branch and reconcile live writers before releasing the lease. If approval, ownership, required context or evidence is absent, stop that submission. Route failures back to the author. A disconnect must never cause verification or submission to be skipped. A completed prerequisite still needs its code on the base used for dependent work.

## Acceptance Criteria

- The installed workflow drives two concurrent plans, resolves a peer question, and refills a free slot before an unrelated slow task ends.
- A verifier catches missing behavior, the author fixes it, and a new verifier passes the corrected revision. A delayed positive verdict cannot approve the new attempt.
- A second session recovers unanswered questions and results. No work starts outside the approved selection. The documented installation and removal preserve unrelated client state.

## Risks

- A model may mistake passing tests for full coverage. Require explicit evidence per criterion and accept a blocked result.
- Logs and live workspaces can expose private data. Use disposable examples, private state and an allowlist for published artifacts.

## Rollout, Observability & Rollback

Pilot in throwaway Git repositories. Record selected, running, blocked, verifying, completed and integrated work separately. Disable new assignments if the installed contract or evidence fails. Preserve work and journal data, then revert the plugin version without changing Anvil or Pi configuration.

## Features

### F001: Live worker assignments and conversations
**Requirements:** R001

### F002: Independent verification and submission
**Requirements:** R002, R003

### F003: Product entry point and release evidence
**Requirements:** R004

## Tasks

### T001: Connect named worker controllers to the board
**Feature:** F001
**Requirements:** R001
**Likely files:** plugin/scripts/assignment.py, tests/test_assignment.py

Bind the selected worker, scoped Anvil tools, authorized checkout and private messages to one assignment. Preserve work on failure or coordinator disconnect.

**Acceptance criteria:**

- A worker claims exactly its offer, reads the packet, reports progress and check results, and stages a frozen candidate. A peer can answer without the coordinator relaying text. On a check failure, report the error and leave the task unfinished.

**Verification:**

- `python3 -m unittest discover -s tests -p test_assignment.py` (covers 1)

### T002: Verify a frozen candidate in a fresh context
**Feature:** F002
**Requirements:** R002, R003
**Likely files:** plugin/scripts/verification.py, tests/test_verification.py

Select the profile and mandatory context, create a disposable verifier workspace and enforce the submission gate. Preserve the frozen candidate during all extra tests.

**Acceptance criteria:**

- Extra tests run in isolation. The initial context excludes the author transcript, peer discussion and prior verdicts. The verifier cannot edit the candidate or submit. Missing criteria, altered inputs, failed checks, author verdicts and outdated attempts cannot pass.

**Verification:**

- `python3 -m unittest discover -s tests -p test_verification.py` (covers 1)

### T003: Drive the workflow from the installed Codex plugin
**Feature:** F003
**Requirements:** R004
**Dependencies:** T001, T002
**Likely files:** plugin/scripts/board.py, plugin/bin/codex-board, plugin/skills/codex-board/SKILL.md, plugin/.codex-plugin/plugin.json, .agents/plugins/marketplace.json, tests/test_board.py

Limit installation to the dedicated plugin directory. Offer setup, diagnostics, preview, active dispatch, questions, status, pause, resume and close. Provide an explicit review and owner boundary for planning, verification and integration. Dispatch only while attached to Codex.

**Acceptance criteria:**

- A clean client discovers one skill. Installation is repeatable and removable. Git history, credentials, journals and development files stay outside the installed package. Reject a second dispatcher and an invalid selection. A restart recovers messages and only a verified claim can complete.

**Verification:**

- `python3 -m unittest discover -s tests -p test_board.py` (covers 1)

### T004: Rehearse and document the public release
**Feature:** F003
**Requirements:** R004
**Dependencies:** T003
**Likely files:** README.md, CHANGELOG.md, CONTRIBUTING.md, SECURITY.md, docs/testing.md, docs/operations.md, tests/test_e2e.py, tests/run.py, tests/live.py, tests/test_public.py, .github/workflows/checks.yml

Give readers a flat getting started path, test expectations, limitations and recovery instructions. Automate the Python and Node suites together in one offline check and provide an opt-in live exercise with synthetic inputs. Verify the release contents and history before publication.

**Acceptance criteria:**

- Follow the public guide in clean Linux and macOS clients. Confirm process isolation on each using actual local Pi sessions. Rehearse dependencies, overlapping files, parallel plans, interrupted dispatch, failed verification, correction, completion and cleanup. Report offline and live evidence separately. Default CI runs both suites and fails if either suite is missing or broken. It needs no model or credentials.

**Verification:**

- `python3 -m unittest discover -s tests` (covers 1)
- `node --test tests/worker.test.mjs` (covers 1)
