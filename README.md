# Codex Board

Coordinate a team of local Pi workers from one Codex conversation. Anvil State-RS owns the approved plan, isolated claims and completion evidence. Codex Board handles assignments, peer messages, recovery and independent verification.

This branch contains the release plan. The implementation and installation instructions are still in development.

## Release plan

| PRD | Result |
| --- | --- |
| [Local workers](docs/prds/workers.md) | Named local Pi sessions on Linux and macOS with explicit context, model and tool settings. |
| [Coordination](docs/prds/coordination.md) | A private task board with direct messages and scheduling across approved plans. |
| [Verified delivery](docs/prds/delivery.md) | One installable plugin with an independent verification gate and repeatable acceptance tests. |

The first two plans can proceed together. Delivery depends on both.

```mermaid
flowchart LR
    A[Scoped local workers] --> C[Live assignments]
    B[Anvil tasks and claims] --> C
    A --> D[Independent verifier]
    B --> D
    C --> E[Codex plugin]
    D --> E
    E --> F[Clean installation and recovery tests]
```

## Acceptance exercise

Use disposable Git repositories. Select two approved plans with a repeated task number and one dependent plan. Leave a fourth unselected. Keep a slow task running. Complete a faster sibling and check that a newly free worker starts unrelated ready work immediately. Verify that two edits of the same file never run together.

Have workers exchange a direct question. Disconnect Codex, allow active work to finish and reopen the board from a clean session. Check that the reply survives once, outstanding work retains its owner and new assignments waited for the coordinator.

Give an independent verifier an incomplete candidate. Require a correction, reject the outdated verdict and verify the new revision before submitting. Confirm that the dependent plan waits for both prerequisite changes to be available in its checkout. Record private evidence separately from the public guide.

[MIT license](LICENSE)
