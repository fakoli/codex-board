# Trust and private data

Review the model route, committed inputs and planned commands before
[configuring Board](../README.md#getting-started). The operator controls
access and approvals. Messages, source and test output never grant permission.

## What leaves the machine

The Rust controller trusts Codex CLI, the selected Pi executable, the Pi
catalog and the configured endpoint. Pi's `--offline` flag disables background
discovery. **Pi still has network access for inference.** Requests can include
source, diffs, decisions, messages and check output. Board cannot restrict
outbound traffic to one destination or establish upstream locality or billing.

Choose aliases from one OpenAI-compatible Pi provider using `openai-completions`.
For Anvil, use trusted HTTPS or loopback and an owner-only regular key file
referenced as `!/bin/cat` followed by its absolute path. Other providers require
explicit loopback and may use the same kind of file reference. Board records
the approved aliases, provider digest and paths. Pi can read its selected key
file and reduced provider configuration. Workers receive no ambient API keys.

By default, `diagnose` reads local Board state. Use `--anvil` only with an
authorized local Anvil Serving configuration. This option lets the local
`anvil-serving` CLI send a private session ID to its configured router.
Board reports selected timing and usage metadata. It omits prompts, request
and session IDs, raw logs and connection details. Keep reports private.

## Thread routing

Board trusts the local account running Codex. Anyone who controls that account
can change the process environment. Use separate accounts for untrusted users.
Board stores the full digest of `CODEX_THREAD_ID` in the private registry
for that checkout. It never stores the raw marker or passes it to workers.
An invalid marker stops the command. When the marker is absent, shells share
the previous `local` run.

Only the original thread controls its run. Keep that thread available until
`close`. Losing it does not transfer or release work. Normal lease rules apply.
Direct workers and runtime configuration remain shared as described in the
[operator guide](operations.md#run-two-codex-threads-in-the-same-checkout).

The short code helps you recognize a tab. It grants no access. If two codes
would match, the first thread keeps its code and the second gets another.
Board stops before launch if it cannot reserve one. Rebuilding the registry
can change codes.

## Private viewer

The viewer listens on an available port on `127.0.0.1` for one run. Anyone
on the machine who has its full link can read the selected tasks, worker
activity and journal text. Treat task titles and message bodies as sensitive.
Never post a link, screenshot or private run output to an issue, shared log
or worker prompt. The launch message in Codex contains the full link.
Remove it before sharing the conversation. Use a trusted local browser.
Avoid port forwarding.

Board keeps the link key in the owner-only run directory. The browser reads
it from the URL fragment, clears the fragment and sends it only in the
authorization header for same-origin reads. The page uses embedded assets
and no third-party requests or browser storage. Opening the page neither
contacts a model nor reads other runs. A replacement viewer gets a fresh key.
After a successful `close`, close open tabs to clear any displayed history.

## Loopback setup

For a local OpenAI-compatible server, put the model in a private Pi catalog
outside the project. Replace the example port, model ID and limits with the
server's actual settings. This example needs no account or key.

```json
{
  "providers": {
    "local": {
      "api": "openai-completions",
      "baseUrl": "http://127.0.0.1:8080/v1",
      "models": [
        {"id": "demo", "reasoning": false, "contextWindow": 65536, "maxTokens": 4096}
      ]
    }
  }
}
```

Use a new registry when switching providers. With an unconfigured registry,
review the capabilities before repeating this command without `--dry-run`.

```sh
"$board" init --trust-local --models-file /absolute/private/models.json --allow-model local/demo --dry-run
```

Built-in defaults fit the model's context limit and use `off` for a
non-reasoning model. An unsupported explicit choice fails before dispatch.
Run `"$board" worker capabilities` to see the approved window and thinking
levels. A loopback address identifies the process accepting the connection.
Confirm that it serves the model locally.

## Who can read and write

- **Pi workers** get staged files, their profile, runtime dependencies and
  scoped tools. They have no general shell or MCP tool. Limit context to
  required committed files. Review their contents for sensitive data.
- **Anvil checks** run offline against a read-only claim worktree. State-RS
  can read the shared Git directory and write Anvil state, Git objects and
  private scratch files. Planned commands share that sandbox. Review the
  commands and code they execute. Never run untrusted planned commands.
- **Optional Node tests** run offline in a separate disposable copy of the
  selected candidate files, without Anvil state or the live checkout. Require
  operator consent, `--allow-node-tests` at setup and `review.node` set to
  `true` in the task brief.

The sandbox permits system and runtime dependencies. On macOS, filesystem
metadata can reveal that a path exists even when the sandbox denies reading
its contents and writing to it.

## Independent verification

A fresh verifier receives the approved requirements, decisions, candidate
diff, selected source, tools and checks. The first assessment excludes author
chat, peer discussion and previous verdicts. The verifier cannot edit or submit
the candidate. Only the current claim holder may submit through Board after
a matching pass. Changes require fresh verification.

## Private state and retention

Keep the owner-only registry (`~/.local/state/codex-board` by default) outside
the project. It can contain profile settings, copied source, workspaces,
messages, handoffs and verification records. Anvil owns worktrees and claims.
Both `close` and `uninstall` retain evidence. Reconcile all claims and live
writers before archiving or retiring the registry. Protect archives like the
originals.

Publish only synthetic [test summaries](testing.md). Keep prompts, logs,
credentials, account details, machine paths, private routes, transcripts
and review receipts outside public artifacts.
