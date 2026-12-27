# Codex Board

Ask Codex to work through approved Anvil plans with a team of local Pi workers.
Follow progress in the conversation, answer questions, and resume from another
session. A fresh verifier checks each candidate before submission. You control
plan approval and integration.

## Getting started

From the Codex Board source checkout, install one local Codex plugin.

```sh
cargo run --locked --release --manifest-path board/Cargo.toml -- install
```

Use Rust 1.89+ with Cargo, a C compiler, Git, Node.js 22+, Codex CLI 0.180.0,
Pi 1.10.0 and Anvil State-RS (`anvil-rs` 0.1.0). Linux needs working Bubblewrap
at `/usr/bin/bwrap`. macOS needs `/usr/bin/sandbox-exec`. Both platforms must
pass the [release checks](docs/testing.md) before a release qualifies.

The installer returns an absolute `binary` path and leaves your `PATH` alone.
Use that path for `board` in the commands below. For the default installation
of this version, set it once in your shell.

```sh
board="${CODEX_HOME:-$HOME/.codex}/plugins/cache/codex-board/codex-board/0.1.0/bin/codex-board"
```

Review [what Pi can access](docs/security.md). Choose a trusted local model
already listed in `~/.pi/agent/models.json`. For Anvil, replace the example
origin with the exact scheme, host and optional port of your trusted router.

```sh
"$board" init --trust-local --anvil-origin https://router.example.invalid --allow-model anvil/llm.primary --dry-run
```

Inspect the proposed capabilities. To authorize optional verifier probes,
include `--allow-node-tests` at setup and enable them in the task brief.
Repeat without `--dry-run` to save the configuration, then run `"$board" doctor`
to check local isolation and settings.
For a different local provider, use an [explicit loopback endpoint](docs/security.md#loopback-setup), omit
`--anvil-origin` and select its `provider/model` with `--allow-model`.
Use `--models-file PATH` to select another Pi catalog.

Open a fresh Codex session at the root of the Git project that owns the approved
plans. Select the **Codex Board** skill and try a preview.

> Preview the api and client plans with two workers. Show the files, checks
> and blockers before taking a claim.

After reviewing the preview, tell Codex which plans to start. The
[operator guide](docs/operations.md) covers named roles, private task briefs,
progress, recovery and removal. No separate board service is required.

If a task seems slow, ask Codex to [diagnose the delay](docs/operations.md#diagnose-a-slow-worker)
or run `"$board" diagnose api:T001` to see the current stage and last activity.

## Project

- [Testing and release evidence](docs/testing.md)
- [Trust and private data](docs/security.md)
- [Contributing](docs/contributing.md)
- [Changes](docs/changelog.md)
- [MIT license](LICENSE) and [attribution](plugin/NOTICE)
