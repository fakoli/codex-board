# Codex Board

Ask Codex to coordinate local Pi workers across approved Anvil plans.
Workers can ask each other questions, leave updates for you and pick up ready
tasks as slots open. A fresh verifier checks each change before submission.
You decide which plans to run and when to integrate the results.

## Getting started

Your first goal is a **preview**. You’ll see which tasks could run together,
what each worker could change and which checks would run. A preview takes no
claims.

**Before you install**, have Git, a C compiler, Rust 1.89+ with Cargo,
Node.js 22+, Codex CLI 0.180.0, Pi 1.10.0 and Anvil State-RS
(`anvil-rs` 0.1.0 or 0.2.0) on your path. Linux needs working Bubblewrap at
`/usr/bin/bwrap`. macOS needs `/usr/bin/sandbox-exec`. You’ll also need a
trusted local model in Pi and a Git project with approved, planned Anvil work.

**Install one copy.** If your Codex marketplace lists Board, use the marketplace
route. Otherwise use the standalone installer.

**Marketplace.** For a registered `fakoli-agent-plugins` catalog, run

```sh
codex plugin add codex-board@fakoli-agent-plugins --json
```

Open a fresh Codex session and ask Codex Board to check setup. The skill builds
the Rust executable on first use. To do this manually, set `root` to the
absolute `installedPath` from the result. Build from that trusted checkout.

```sh
(cd "$root" && cargo build --locked --release --manifest-path board/Cargo.toml --target-dir board/target)
board="$root/board/target/release/codex-board"
```

Rebuild after a Board upgrade, then run `"$board" doctor` to check the
installed version and Anvil CLI. Skip the standalone installer.

**Standalone.** From the root of the Codex Board source checkout, run

```sh
cargo run --locked --release --manifest-path board/Cargo.toml -- install
```

Look for `"installed":true` and the absolute `binary` path. The installer leaves
your `PATH` alone. For this version’s default install, set `board` in your shell.

```sh
board="${CODEX_HOME:-$HOME/.codex}/plugins/cache/codex-board/codex-board/0.1.1/bin/codex-board"
```

**Choose one provider.** Review [what Pi can send](docs/security.md) first.
`--trust-local` confirms you checked the local route. Pi still
has network access. Verify the route with whoever runs the model.

For Anvil, replace the example origin with your router’s scheme, host and
optional port. Use an alias from `~/.pi/agent/models.json`. If you use another
local server, follow [loopback setup](docs/security.md#loopback-setup) instead,
then continue with the same checks below.

```sh
"$board" init --trust-local --anvil-origin https://router.example.invalid \
  --allow-model anvil/llm.primary --dry-run
```

Check for `"configured":false`, the intended alias, context window and thinking
levels. If you see `Missing configured model`, match the provider and model ID
in the Pi catalog. Use `--models-file PATH` for a different catalog.

**Save and check.** Repeat your chosen command without `--dry-run` and look for
`"configured":true`. Only add `--allow-node-tests` if you authorize
[disposable verifier tests](docs/security.md#who-can-read-and-write).

```sh
"$board" doctor
```

Check the reported platform under `isolation`, the Anvil version and the model.
Use `anvil-rs --version` to check the CLI. Board supports 0.1.0 and 0.2.0.
This checks local setup without sending a model request.

**Preview your project.** Open a fresh Codex session at the root of the Git
project that owns the plans. Select **Codex Board** and ask it to list the
plans with `anvil-rs prd list`. For example, `PRD-api` and `PRD-client` become
`api` and `client` in Board. Substitute your own plan names.

> Check for an existing run first. If there’s none, preview api and client with
> two workers. Show the proposed files, permissions, checks and blockers.
> Stop before taking a claim.

You should see qualified task IDs such as `api:T001` or a reason work is
blocked. If no plans appear, check the project root and the plan status in
Anvil. Board cannot create or approve plans. When you’re ready, tell Codex
which plans to start.

For independent runs in the same checkout, start plans from separate Codex
threads. See the [operator guide](docs/operations.md) to reuse a worker, resume
a run or remove the plugin. For a slow task, ask Codex to
[diagnose the delay](docs/operations.md#diagnose-a-slow-worker) or run
`"$board" diagnose api:T001` with your own task ID.

## Project

- [Testing and release evidence](docs/testing.md)
- [Trust and private data](docs/security.md)
- [Contributing](docs/contributing.md)
- [Changes](docs/changelog.md)
- [MIT license](LICENSE) and [attribution](plugin/NOTICE)
