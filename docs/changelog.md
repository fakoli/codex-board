# Changes

## Unreleased

- Align Board packages at 0.1.1 and support Anvil State-RS 0.1.0 and 0.2.0.
  Rebuild the installed executable after upgrading and run `doctor`.
- Package the Rust controller, Pi tool extension and one Codex skill together.
- Coordinate named workers across approved Anvil plans. Preserve assignments,
  messages and unanswered questions across Codex sessions.
- Require independent verification of the frozen change before submission.
  Keep plan approval and branch integration with the owner.
- Measure installed commands and automatic Pi tool replies separately.
  Show live activity and deliberate waits, with optional local router timing.
- Check the managed plugin version before replacing it on upgrade or rollback.

Release requires fresh [Linux and macOS acceptance evidence](testing.md) for
the same revision. This entry records the scope under test.
