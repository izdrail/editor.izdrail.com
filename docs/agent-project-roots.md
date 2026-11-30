# Extra read-only project roots (parity row 18, v1)

An agent project can read more than one folder. The extra folders are read-only.

## Set up

Create a TOML file in the editor's config directory, under `agent-projects/`. The file name is the first 16 hex characters of the SHA-256 of the main project's canonical path (`project_roots::config_file`). The file is per user and lives outside every project, so a cloned repository cannot add roots and the agent cannot write the file.

```toml
[[root]]
name = "docs"
path = "/home/you/work/docs"

[[root]]
name = "api"
path = "/home/you/work/api"
```

Names are 1 to 32 characters of `a-z 0-9 - _`. Paths must be absolute folders. At most 4 roots. Entries that are the filesystem root, overlap the main project or another root, repeat a name or cannot be opened are skipped, and the run shows a "Project roots" step saying why.

## What the agent can do

Ask, Plan and Act can `read_file`, `search` and `regex_search` the extra roots. Paths are written `@name/relative/path`; search results from an extra root carry the same prefix. The prompt names the roots and says they are read-only. Each root is opened as its own pinned reader with the same rules as the main project: no dot files, `vendor`, `node_modules`, secrets, gitignored files, `..` or symlink escapes.

An unknown `@name` is refused, never read from the main project.

## What stays on the main project only

- Act proposals. A proposal path starting with `@` is invalid, so no change can be staged outside the main root.
- `run_command`, checkpoints, review, Apply, `/goal` verify.
- `AGENTS.md` loading, `/context`, `@file` mentions in the composer, symbol search and MCP.

Not in v1: a UI for editing the roots file, writes to extra roots, @mentions into them, ACP agents (they use their own roots).
