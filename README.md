# Codex Board

Run approved Anvil tasks with local Pi workers from a Codex conversation.
Codex coordinates the work. Pi authors work in separate Git worktrees and a
fresh verifier checks each change. Open the private dashboard to see who's
working, what they're saying and which tasks are waiting in Anvil State-RS.

**[Install Board and preview your first task](docs/getting-started.md)**
· [Watch a run](docs/operations.md#watch-the-run)
· [Recover a run](docs/operations.md#follow-and-recover-a-run)

## Getting started

Start with a preview. It takes no claims and makes no model calls.

> Use Codex Board to check for an existing run. If there’s none, preview
> `labels` with one worker. Show the files, permissions, checks and blockers.
> Stop before taking a claim.

Use the short name of your approved Anvil plan in place of `labels`. The [worked example](docs/getting-started.md#first-preview)
shows how to prepare one and when to authorize dispatch.

### Install one copy

On Linux or macOS, check [prerequisites and existing installs](docs/getting-started.md)
first. Run `anvil-rs --version` and confirm 0.1.0 or 0.2.0. With a fresh
Codex profile, use the marketplace.

```sh
codex plugin marketplace add fakoli/agent-plugins --json
codex plugin add codex-board@fakoli-agent-plugins --json
```

The skill builds Board on first use. Rebuild after a Board upgrade. Set
`root` to the trusted `installedPath` from the second command and run

```sh
(cd "$root" && cargo build --locked --release --manifest-path board/Cargo.toml --target-dir board/target)
board="$root/board/target/release/codex-board"
```

**Standalone alternative.** From a reviewed Board source checkout, run
the installer. The second line uses its default `binary` path.

```sh
cargo run --locked --release --manifest-path board/Cargo.toml -- install
board="${CODEX_HOME:-$HOME/.codex}/plugins/cache/codex-board/codex-board/0.1.1/bin/codex-board"
```

[Check your model route](docs/getting-started.md#choose-a-provider) before
using `--trust-local`. Inspect `--dry-run`, save the approved configuration
and run `"$board" doctor`. Open a fresh Codex session in the project to
preview its plan.

## Project

- [Operate Board and troubleshoot delays](docs/operations.md)
- [Trust and private data](docs/security.md)
- [Testing and release evidence](docs/testing.md)
- [Contributing](docs/contributing.md) and [changes](docs/changelog.md)
- [Licensing and reuse](docs/licensing.md) · [MIT license](LICENSE) · [Attribution](plugin/NOTICE)
