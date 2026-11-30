# /goal: a bounded, owner-gated Act loop

`/goal <objective> --verify "<command>"` keeps working on an objective across rounds until the verify command exits 0. It is not a walk-away mode.

Each round:
1. Act runs on the objective (plus the last failure output, quoted as data) and stages a proposal. Nothing is applied by the agent.
2. You review and Apply the proposal (the normal review card). Apply changes open buffers only.
3. You save the changed files. Verify tests the files on disk, so the Run verify button refuses while a changed file is unsaved or a proposal is still pending.
4. You click Run verify. That click approves that exact command once. Exit 0 ends the goal as done. Anything else (non-zero exit, timeout, signal, cancel) feeds the output into the next round.

Limits, enforced in code (lapce-app/src/goal.rs): 5 rounds, 30 minutes of agent time (owner wait on approval cards is counted in v1, which is stricter), 10 minutes per verify run, the usual 32 files and 2 MiB per proposal. The goal also stops if the verify output is identical twice in a row. Stop goal ends it at any point, and New chat clears it.

The model's own claim never counts as done. The verify command is required for that reason.

Not covered in v1: running without clicks (that needs an isolated copy of the project, a separate decision), ACP agents, `--verify` commands that need more than one line, persisting a goal across restarts.
