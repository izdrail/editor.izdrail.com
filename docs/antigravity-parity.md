# Antigravity parity: checklist, status and numbering

Rebuilt 2026-11-30 from the official Antigravity docs (https://antigravity.google/docs/features/, /slash-commands/, /agent/, /cli/acp/). The October "one to one" checklist was never committed, so this table is the only numbered list. "Landed" means merged, unit tested and green on hosted CI; GUI checks are listed separately in docs/usage/hosted-acceptance.md. Cloud, paid and Google-hosted rows are out of scope.

## Status by row

| # | Feature | Status |
|---|---|---|
| 1 | Plan mode and plan artifacts | present |
| 2 | Act with reviewed edits | present (full-file proposals, open buffers only) |
| 3 | Artifacts: plans, walkthroughs, diffs | present (no browser recordings) |
| 4 | Tool permissions / approvals | native loop present; ACP Allow/Deny card landed (one-shot only, no "always") |
| 5 | Terminal sandbox | partial |
| 6 | MCP servers | present (no MCP Apps) |
| 7 | Mentions | `@file` and `@rules` landed; quote-selection and past-conversation mentions not built |
| 8 | /btw | present |
| 9 | /learn | present |
| 10 | /schedule | present (no "wake in same conversation") |
| 11 | /goal | landed as owner-gated rounds (docs/goal.md); walk-away mode not built, a separate decision |
| 12 | /grill-me | landed |
| 13 | /compact, /context | landed |
| 14 | /resume, /fork | `/fork` landed |
| 15 | Subagents, swarm, teamwork, boost, Orchestrator | out of scope |
| 16 | Browser subagent | parked, needs a design discussion |
| 17 | AGENTS.md, rules | `AGENTS.md` loading landed (docs/project-rules.md); skills, hooks and plugins not built |
| 18 | Multi-folder agent projects | read-only extra roots landed (docs/agent-project-roots.md); writes and mentions into them not built |
| 19 | Diff viewer | `Git: File History` and `Git: Compare With Branch or Tag` landed (docs/git-history.md); no panel or side-by-side |
| 20 | Tab autocomplete | present |
| 21 | Voice dictation | out of scope |
| 22 | Remote Control, Remote Agents, SSH | out of scope |
| 23 | Antigravity as ACP agent | present; a signed-in turn was never verified |

## Old numbering in code and docs

Some comments and docs use numbers from an October working list that does not match the table above. They are history, not rows of this table. Do not use them to look up status.

| Where | Old reference | What it actually is |
|---|---|---|
| `lapce-app/src/agent_loop.rs` (plan artifact) | "parity row 12" | Markdown plan artifact; see row 1 and row 3 above |
| `lapce-app/src/chat.rs` (slash commands) | "parity row 15, honest subset" | The slash command set (/btw, /learn, /plan, /schedule); see rows 8 to 10 above |
| `lapce-app/src/chat.rs` (knowledge notes) | "row 24 seed" | /learn project knowledge notes; see row 9 above |
| `docs/agent-edit-attribution.md` | "parity row 22" | Agent-edit attribution in source control, no row in the table above |
| `docs/agent-web-fetch.md`, `lapce-app/src/agent_web.rs` | "parity item 5" | Agent web fetch tool, no row in the table above |
| `docs/agent-anthropic-wire.md`, `lapce-app/src/agent_anthropic.rs` | "parity item 6" | Anthropic wire adapter, no row in the table above |

Comments inside the code from the recent work say "parity row N" with N from the table above (for example `/goal` is row 11, `/fork` is row 14).
