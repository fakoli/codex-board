# Get started with Codex Board

Your first goal is to see what one worker **would** change, without
claiming a task. You can stop at the preview. Running the task later
requires your explicit approval and a working local model.

## Before you install

If you already have Codex, check for earlier installations. On a new
machine, [install the prerequisites](#trusted-sources) first.

1. Run `codex plugin marketplace list --json` and `codex plugin list --json`.
   Look for Board under `fakoli-agent-plugins` or `codex-board`. If you have
   it already, use [refresh or removal](operations.md#rollback-and-removal).
2. If Board is installed, ask each original Codex thread to check `"$board" status` with its own
   installed copy. A terminal cannot see another thread’s run. Settle open
   work before changing an installation.
3. Check `git status --short` in any existing source and catalog checkouts.
   Preserve edits, unrelated plugins, configuration and the private registry
   (default `~/.local/state/codex-board`). Stop on conflicts or uncertain ownership.

## Trusted sources

Make these tools available on your path. Board runs on Linux and macOS. Use one
trusted local model in Pi. Anvil State-RS keeps the plans and claims.

| Prerequisite | Source or requirement |
| --- | --- |
| Pi 1.10.0 | [pi.dev](https://pi.dev/) |
| Codex CLI 0.180.0 | [Codex CLI documentation](https://developers.openai.com/codex/cli/) |
| Rust 1.89+ with Cargo | [rustup](https://rustup.rs/) |
| Node.js 22+ | [Node.js downloads](https://nodejs.org/en/download) |
| Anvil State-RS 0.1.0 or 0.2.0 | [Anvil State-RS releases](https://github.com/fakoli/anvil-state-rs/releases) |
| Git and C compiler | Your operating system’s package manager |
| Linux sandbox | Working `/usr/bin/bwrap` from [Bubblewrap](https://github.com/containers/bubblewrap) |
| macOS sandbox | `/usr/bin/sandbox-exec` |

## Install one copy

Choose one path. Do not run both installers for one profile.

### Marketplace copy

In a fresh profile, register the public catalog, confirm `fakoli-agent-plugins`
is listed and add Board. Skip registration if that catalog is already present.

```sh
codex plugin marketplace add fakoli/agent-plugins --json
codex plugin marketplace list --json
codex plugin add codex-board@fakoli-agent-plugins --json
```

Set `root` to the absolute `installedPath` returned by the last command.
In the shell you will use for setup, compare the commit with Board’s `source.sha` in
`codex plugin list --marketplace fakoli-agent-plugins --json`. Several
revisions can have the same version number.

```sh
git -C "$root" rev-parse HEAD
```

In a fresh Codex session, check that the **Codex Board** skill comes from
`codex-board@fakoli-agent-plugins`. Its
skill lives at `$root/plugin/skills/codex-board/SKILL.md`. Stop if the
revision or path differs. The skill builds a missing executable. To build
manually or refresh an existing build, use that trusted plugin checkout.

```sh
(cd "$root" && cargo build --locked --release --manifest-path board/Cargo.toml --target-dir board/target)
board="$root/board/target/release/codex-board"
```

### Standalone copy

Clone the public source, check the revision and run the installer.

```sh
git clone https://github.com/fakoli/codex-board.git
cd codex-board
git rev-parse HEAD
cargo run --locked --release --manifest-path board/Cargo.toml -- install
```

Look for `"installed":true` and the absolute `binary` path. The installer
leaves `PATH` unchanged. Use this setting for the default installation.

```sh
board="${CODEX_HOME:-$HOME/.codex}/plugins/cache/codex-board/codex-board/0.1.1/bin/codex-board"
```

In a fresh session confirm the skill comes from `codex-board@codex-board`.
Its `skills/codex-board/SKILL.md` is inside the reported `plugin` directory.
From the skill directory, `../../bin/codex-board` must resolve to `binary`.
Stop if both copies appear or the path differs.

## Choose a provider

Run the following Board commands in your Git project with `board` set to
the absolute executable path from the installation you chose.

Use one provider per registry. If you have a working configuration, keep it
and skip to `doctor`. Review [what Pi can send](security.md#what-leaves-the-machine).
Pi has network access. Verify who serves the model and where requests go
before using `--trust-local`.

- **Local OpenAI-compatible server** — follow [loopback setup](security.md#loopback-setup).
  Use your actual model and limits. Skip the Anvil router example.
- **Anvil router** — replace the example origin below with your router’s
  scheme, host and optional port. Use an alias from `~/.pi/agent/models.json`.

```sh
"$board" init --trust-local --anvil-origin https://router.example.invalid \
  --allow-model anvil/llm.primary --dry-run
```

Check for `"configured":false`, the expected model, context window and
thinking levels. If they match, repeat your chosen command without
`--dry-run`. Expect `"configured":true`. Only enable `--allow-node-tests`
when authorizing [additional verifier tests](security.md#who-can-read-and-write).

```sh
"$board" doctor
```

Confirm `isolation`, the Anvil version and the approved model. This checks
configuration without calling the model. Resolve [setup errors](operations.md#recover-common-blockers)
before continuing.

## First preview

Use a Git project with approved, planned work. If you need a practice
project, ask Codex to set up the following example in a **new disposable
repository** with its own history.

> Commit three files. Put the word `tasks` in `unit.txt` and a placeholder
> comment in `label.mjs`. Have `check-label.mjs` import the named constant
> `unit` from `./label.mjs` and assert that it equals `"tasks"`. Initialize
> Anvil State-RS only in this new repository. Draft a product requirements
> document (PRD) called `labels` with one task, `T001`. Only `label.mjs` may
> change. Export `unit` as a string literal matching the trimmed contents of
> `unit.txt`. Verify with `node check-label.mjs`. Stop for my review.

Review the exact PRD and check. Only the owner can authorize approval.
After approval, have Anvil plan that revision. Board never creates or
approves plans. Open the project root in Codex, select **Codex Board** and
ask for `anvil-rs prd list`. `PRD-labels` appears as `labels` in Board.
If there’s no approved work, stop here.

> Check for an existing run first. If there is none, preview `labels` with
> one worker. Show the files, permissions, checks and blockers for
> `labels:T001`. Stop before taking a claim.

The underlying commands are

```sh
"$board" status
"$board" preview labels --jobs 1
```

Expect one ready task, `labels:T001`, or a [reason it’s blocked](operations.md#recover-common-blockers).
Check that only `label.mjs` is writable and that the proposed check matches
the PRD. Preview takes no claim, edits no file and starts no worker.

## Start and follow the run

**Only send this second prompt if you want to run the task.** Starting
authorizes a local model request and the reviewed commands.

> Start labels with one worker named `atlas`. Include the committed `unit.txt`
> as read-only context for both the author and the independent reviewer.
> Preview this [worker brief](operations.md#choose-a-worker-and-verifier)
> before dispatch. Stop on any unexpected change in scope.

The original Codex thread shows a launch message like this example.

> **Codex Board is running** · Session `a2c401b95e`
>
> Anvil plans `labels` · Workers dispatched `1`
>
> **Open live dashboard**

In a real run the last line is a private link. Match the code and plans to
the browser tab. The count is how many workers actually started and can be
zero. Open the dashboard on the same machine to follow messages, worker
timing and Anvil progress. [Keep the link and contents private](security.md#private-viewer).

Only the original Codex thread can steer this run. Answer questions there.
If the viewer disappears, ask for `web` in that thread. Use `resume` to
advance the run. A fresh verifier checks the frozen change independently.
The claim holder can submit only after a matching pass. Changes require a
new check. Review and integrate the checked commit separately, even if
Anvil reports the task done. Once settled, ask Codex to `close` the run
and close the browser tab.

[Recovery and removal](operations.md#rollback-and-removal) · [License and credits](licensing.md)
