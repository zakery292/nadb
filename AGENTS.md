# nadb — for Codex and other agents

Read [CLAUDE.md](CLAUDE.md) before you start: its rules hold for every agent, whatever its name. If there is a
`CLAUDE.local.md`, read that too; it is about this machine and is never committed.

The ones that cost most when they are forgotten:

- Do the task you were given and nothing beside it. Other finds get one line in `docs/known-faults.md`.
- No lists of made-up queries, and no work on single entries of the old ones.
- Two failed attempts at the same fault: stop and report.
- A review looks at the change, not at all of nadb: one round, about 30 minutes.
- Your own branch and worktree. Only the leader merges to `main`.
