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

- R001: Let the operator validate native Pi RPC on Linux and macOS. Ship a native Rust executable requiring Git, Node and a supported Pi executable. Do not require Python. Use Bubblewrap on Linux and native sandbox policies on macOS. Verify file boundaries on each platform before dispatch. Pin the selected Pi model, supported thinking level and context window. Accept a trusted Anvil provider or an explicitly configured local OpenAI-compatible provider on loopback. Refuse unsupported hosts, ambiguous settings, changed endpoints and model mismatches before accepting work.
- R002: Retain reusable role instructions and private per-project bindings. Supply the task with exact input revisions, context files and writable paths. Permit only the selected tools. Keep verification sessions fresh and keep source read-only for review. Never grant an arbitrary shell, unrestricted MCP access or a user's home directory to workers.
- R003: Run multiple named sessions concurrently. Support progress, direct questions and replies, targeted messages, steering, cancellation and recovery after a client exits. Close workers after a completed assignment unless follow-up is expected. After five idle minutes by default, close a retained session. Reopen the role with a fresh conversation. Active work and unanswered questions are outside the idle timer.

## Success Metrics & KPIs

On each release, require zero model substitutions, zero cross-project file transfers and zero active workers after a successful closeout. Check simultaneous execution, explicit close and configurable idle expiry in every automated test run. Measure the five-minute default in a live acceptance run. While processing, publish progress at least every five seconds. Report the last actual activity separately from a heartbeat. Flag delays without cancelling a worker or changing its model.

## Architecture & Technical Constraints

Port the MIT-licensed named-worker behavior to Rust with attribution. Retain the small JavaScript extension required by Pi. Package the needed runtime and its license in the plugin directory. Use only approved provider settings and local key-file references where required. Never inherit ambient API credentials or use a paid endpoint. Check actual runtime metadata at startup and handoff. For Anvil, the operator must explicitly trust a local-only route over HTTPS or loopback and provide an owner-only key file. Other providers must use an explicit loopback URL with an optional owner-only key file. Reject ambient keys, known billed providers, external model URLs in generic mode, unapproved aliases and unexpected endpoint changes. The operator controls upstream billing and routing. A client cannot prove either from an alias alone.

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

Pilot with a disposable registry on each supported platform. Inspect lifecycle transitions, effective settings and tool outcomes. If isolation or model identity fails, disable dispatch and restore the previous package. Leave existing worker registries and client configuration intact.

## Features

### F001: Local provider and process isolation
**Requirements:** R001, R002

### F002: Interactive named sessions
**Requirements:** R003

## Tasks

### T004: Build the native package and private file controls
**Feature:** F001
**Requirements:** R001, R002
**Likely files:** board/Cargo.toml, board/Cargo.lock, board/src/lib.rs, board/src/main.rs, board/src/files.rs, .gitignore

Set up one Rust crate, a locked dependency graph and owner-only state with bounded atomic writes. Exclude local build outputs.

**Acceptance criteria:**

- Reject unsafe paths, linked files and invalid ownership. Concurrent state writes preserve complete documents and private permissions.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --lib files` (covers 1)

### T005: Pin local models and isolate Pi on both platforms
**Feature:** F001
**Requirements:** R001, R002
**Dependencies:** T004
**Likely files:** board/src/runtime.rs, board/src/isolation.rs, board/src/profiles.rs, board/tests/runtime.rs, board/src/lib.rs

Bind approved role grants and exact Git inputs to a pinned provider. Probe the native sandbox.

**Acceptance criteria:**

- Explicit consent, endpoint policy, missing prerequisites, role limits, file scoping, changed settings and real native isolation are exercised on each supported OS.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --test runtime` (covers 1)

### T006: Expose the scoped Pi tool contract
**Feature:** F001
**Requirements:** R001, R002
**Dependencies:** T004
**Likely files:** plugin/extensions/worker.mjs, plugin/extensions/coordination.js, plugin/package.json, plugin/NOTICE, plugin/LICENSE, tests/worker.test.mjs

Preserve the license and attribution. Keep the Pi extension limited to granted tools and a bounded JSON request channel. Permit disposable verifier probes only with explicit approval.

**Acceptance criteria:**

- Valid tools and responses work. Malformed responses, mismatched permissions and unauthorized reads and writes are refused.

**Verification:**

- `node --test tests/worker.test.mjs` (covers 1)

### T007: Run interactive named Pi sessions in Rust
**Feature:** F002
**Requirements:** R003
**Dependencies:** T005, T006
**Likely files:** board/src/rpc.rs, board/src/workers.rs, board/tests/workers.rs, board/tests/common/pi.rs, board/src/lib.rs

Control each conversation independently with local IPC. Track startup, model turns, waiting, tools and handoff durations.

**Acceptance criteria:**

- Concurrent sessions, direct questions, exact controls, partial recovery, reuse and expiry work. Delayed activity is visible within five seconds. Reject mismatched models, scopes and session identifiers.

**Verification:**

- `cargo test --locked --manifest-path board/Cargo.toml --test workers` (covers 1)
