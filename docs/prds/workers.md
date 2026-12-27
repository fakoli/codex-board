# Project: Codex Board local workers

## Summary

A developer uses a named team of local Pi workers from Codex. A role remembers its purpose, model budget and tools. Each project has separate files and conversations. The owner can see what ran and shut down a session without losing the role.

## Problem Statement

Developers currently assemble worker prompts, file grants and process settings by hand. A shared worker name can obscure which assignment, repository or model it actually used. Public installations must work without the original developer's accounts or private settings.

## Target Users & Journeys

As a developer, I want a local worker that can edit the files named in a work packet. As a coordinator, I want to ask for follow-up work, see questions and retire the process when its task is complete. As a maintainer, I need to diagnose invalid configuration before any prompts leave the machine.

## Goals

- Validate one explicitly chosen local runtime before sending any assignment.
- Allow a role to be reused across projects without transferring files or conversational history.
- Report the actual session, selected model, granted tools, status and handoff for each worker.

## Non-Goals

- Managing inference servers, provisioning infrastructure or changing the user's other model clients.
- Hosted model routing, silent fallback or automatic model promotion.
- Copying a user's existing conversation history into a new install.

## Requirements

- R001: Let the operator validate native Pi RPC on Linux with Git, Python, Bubblewrap and a standalone Pi executable. Pin the selected Pi model, supported thinking level and context window. Accept a trusted Anvil provider or an explicitly configured local OpenAI-compatible provider on loopback. Refuse unsupported hosts, ambiguous settings, changed endpoints and model mismatches before accepting work.
- R002: Retain reusable role instructions and private per-project bindings. Supply the task with exact input revisions, context files and writable paths. Permit only the selected tools. Keep verification sessions fresh and keep source read-only for review. Never grant an arbitrary shell, unrestricted MCP access or a user's home directory to workers.
- R003: Run multiple named sessions concurrently. Support progress, direct questions and replies, targeted messages, steering, cancellation and recovery after a client exits. Close workers after a completed assignment unless follow-up is expected. After five idle minutes by default, close a retained session. Reopen the role with a fresh conversation. Active work and unanswered questions are outside the idle timer.

## Success Metrics & KPIs

On each release, require zero model substitutions, zero cross-project file transfers and zero active workers after a successful closeout. Check simultaneous execution, explicit close and configurable idle expiry in every automated test run. Measure the five-minute default in a live acceptance run.

## Architecture & Technical Constraints

Reuse the existing MIT-licensed named-worker implementation with attribution. Package the needed runtime with this product. Use only approved provider settings and local key-file references where required. Never inherit ambient API credentials or use a paid endpoint. Check actual runtime metadata at startup and handoff. A configured model name alone cannot prove the identity of a server behind an alias.

Limit access to owner-private controls and task-scoped files. Keep the new registry independent of previous installations. No automatic migration. Preserve the last handoff when a new client reconnects. Provide machine-readable state without placing sensitive message bodies in the global roster.

## Edge Cases & Failure Modes

Fail clearly on a missing isolation dependency or unavailable model. Refuse unsafe file paths and stale question IDs. If two clients start the same name, grant at most one active owner. If Pi exits early, record an interruption and preserve partial output for inspection.

## Acceptance Criteria

- An operator can check compatibility without starting inference. A model or endpoint mismatch blocks dispatch.
- Two checkouts using the same role receive their own committed inputs and outputs. One worker cannot write the other's files.
- A worker can ask a question and resume. Closing the process leaves the role available. Reopening has a new session identifier and no previous messages.

## Risks

- Provider metadata can change after setup. Validate the pinned configuration and runtime response before use.
- Concurrent shutdown and restart can misattribute an answer. Bind replies to an active session and question.

## Rollout, Observability & Rollback

Pilot with a disposable registry. Inspect lifecycle transitions, effective settings and tool outcomes. If isolation or model identity fails, disable dispatch and restore the previous package. Leave existing worker registries and client configuration intact.

## Features

### F001: Local provider and process isolation
**Requirements:** R001, R002

### F002: Interactive named sessions
**Requirements:** R003

## Tasks

### T001: Package local Pi configuration and file scoping
**Feature:** F001
**Requirements:** R001, R002
**Likely files:** scripts/coordinate.py, scripts/worker_profiles.py, scripts/worker_runtime.py, extensions/coordination.js, package.json, NOTICE, tests/test_runtime.py

Port the minimum shared helpers, local runtime, role definitions and scoped Git staging. Preserve notices and use synthetic fixture settings.

**Acceptance criteria:**

- Explicit provider selection, missing prerequisites, unsupported options, changed settings, ambiguous models, exact source selection and refused paths are covered offline. The product does not read another plugin's files at runtime.

**Verification:**

- `python3 -m unittest discover -s tests -p test_runtime.py` (covers 1)

### T002: Expose role-scoped Pi tools
**Feature:** F001
**Requirements:** R001, R002
**Dependencies:** T001
**Likely files:** extensions/worker.mjs, tests/worker.test.mjs

Add a single bounded request and response path for assignment context, messages, checks and evidence. Keep tools absent when the profile does not permit them.

**Acceptance criteria:**

- A stub Pi extension host demonstrates role-specific tools, valid replies, malformed input refusal and isolation of context, file grants and tools.

**Verification:**

- `node --test tests/worker.test.mjs` (covers 1)

### T003: Manage conversations, direct requests and shutdown
**Feature:** F002
**Requirements:** R003
**Dependencies:** T001
**Likely files:** scripts/worker_rpc.py, scripts/workers.py, tests/test_workers.py

Adapt the named worker lifecycle and provide structured RPC events to the board without waiting for the entire batch.

**Acceptance criteria:**

- Concurrent sessions complete independently. Replies, reuse, expiry, interruption, cancellation and orderly shutdown preserve ownership across projects and reject stale controls.

**Verification:**

- `python3 -m unittest discover -s tests -p test_workers.py` (covers 1)
