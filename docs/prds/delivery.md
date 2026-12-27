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

Package a Rust binary and the Pi tool extension without a Python runtime dependency. Run optional JavaScript probes in disposable offline copies with operator consent. Only the claim-bound controller may issue a final submission. Match the project, PRD revision, task, attempt, claim generation, frozen base, commit and tree, checks and verification scope. Enforce tool permissions outside prompts. Treat messages, source and test output as data. Keep test processes separate from the user's home, credentials and active checkout. Maintain compatibility with existing worker profiles without mutating another installation. Record concise private evidence and publish only synthetic examples. Hold a release until both platform suites, native isolation probes and fresh opt-in live trials have passed on the same candidate. A missing or skipped trial leaves the release unqualified. Include a reproducible installed reply benchmark with p50, p95, maximum, sample count and misses. Exercise the 100 ms p95 target and five-second progress interval on each platform. For each platform use at least 50 replies per population. Measure installed CLI launch through durable acknowledgment separately from automatic nonwaiting Pi tool request through controller reply. Exclude model time, Pi startup, deliberate waits and test or check execution from both populations and report each excluded stage separately. Use nearest-rank percentiles. Include all eligible samples, including the first invocation. Flag individual delays immediately with their stage and keep processing.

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

### T005: Connect scoped authors and peer tools in Rust
**Feature:** F001
**Requirements:** R001
**Likely files:** board/src/assignment.rs, board/tests/assignment.rs, board/src/lib.rs

Bind a selected worker, scoped tools, exact worktree and private board to an assignment. Preserve the work on failure.

**Acceptance criteria:**

- An author claims exactly its offer, reads the packet, exchanges a peer reply directly, reports check failures and freezes only the checked candidate. Reject edits made after the last check.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --test assignment` (covers 1)

### T006: Verify each candidate in a fresh Pi conversation
**Feature:** F002
**Requirements:** R002, R003
**Likely files:** board/src/verification.rs, board/tests/verification.rs

Select a profile, give the verifier a curated brief, enforce read-only context and run approved probes in a disposable copy.

**Acceptance criteria:**

- Missing evidence, stale or author-issued verdicts, altered inputs and failed checks cannot pass. The verifier has neither author chat nor write or submission rights to the candidate.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --test verification` (covers 1)

### T007: Define the Codex skill and distribution boundary
**Feature:** F003
**Requirements:** R004
**Likely files:** plugin/skills/codex-board/SKILL.md, plugin/skills/codex-board/agents/openai.yaml, plugin/.codex-plugin/plugin.json, .agents/plugins/marketplace.json, .agents/plugins/manifest.test.mjs

Ship one coordinating skill with the dedicated plugin manifest and a local marketplace entry.

**Acceptance criteria:**

- The manifests identify one installable plugin and reject invalid package paths. The skill explains operator control of approvals and integration, independent verification, latency and recovery.

**Verification:**

- `node --test .agents/plugins/manifest.test.mjs` (covers 1)

### T008: Ship one Codex plugin and active coordinator
**Feature:** F003
**Requirements:** R004
**Dependencies:** T005, T006, T007
**Likely files:** board/src/board.rs, board/src/cli.rs, board/src/dispatch.rs, board/src/install.rs, board/src/main.rs, board/tests/board.rs, board/src/lib.rs

Build the install, diagnostics, preview, dispatch, status, messages, latency, retry, recovery and close commands. Keep approvals and integration with the owner.

**Acceptance criteria:**

- Two clean clients discover exactly one skill. Reinstall and removal preserve other state. Reject duplicate dispatch and invalid selection. Recover messages and require an independent pass before submission.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --test board` (covers 1)

### T009: Document and rehearse the native release
**Feature:** F003
**Requirements:** R004
**Dependencies:** T008
**Likely files:** README.md, docs/changelog.md, docs/contributing.md, docs/security.md, docs/testing.md, docs/operations.md, docs/guide.test.mjs

Publish a short install path, private data boundaries, operating guide and release evidence protocol. Include rollback and removal.

**Acceptance criteria:**

- Guides cover both platforms, offline and opt-in live testing, accurate exposure and trust boundaries, latency targets, recovery and control of integration.

**Verification:**

- `node --test docs/guide.test.mjs` (covers 1)

### T010: Qualify the native installation on Linux and macOS
**Feature:** F003
**Requirements:** R004
**Dependencies:** T009
**Likely files:** board/tests/e2e.rs, board/tests/live.rs, board/tests/public.rs, .github/workflows/checks.yml

Run Rust and Pi extension suites together with no accounts. Validate live work through an explicit opt-in exercise on disposable repositories.

**Acceptance criteria:**

- Same candidate passes clean installation and native isolation on both systems. On both systems, measure live default five-minute idle closure and fresh conversation on role reuse. Keep active work and pending questions alive. Require five-second progress and the two defined Board-only p95 populations at or below 100 ms each. Report p50, p95, maximum, count and misses per population, flag each delay immediately by stage, retain work and report excluded stages separately. Rehearse multiple plans, overlapping tasks, peer messages, disconnect, refusal, independent correction, integration and cleanup. CI must fail on missing or failed suites.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml` (covers 1)
- `node --test` (covers 1)
