# Project rules file (AGENTS.md)

Ask, Plan and Act read `AGENTS.md` from the project root and add up to 8 KiB (the head of the file) to the prompt as labelled project guidance.

- Only the root `AGENTS.md`. Symlinks, directories, non-UTF-8 files and files that are missing or empty are ignored.
- The text is data from the project, not from you. It is wrapped in `<project_rules>` with an instruction to follow it for style and conventions only. Tool access, permissions and the owner-review step are enforced in code and no rules text changes them.
- Not sent to Chat mode or to ACP agents. ACP agents (Antigravity, Claude Code, Codex, opencode) read their own rules files.
- Nothing is written to your project.

Parity: Antigravity project rules (https://antigravity.google/docs/features/ "Skills, rules, and MCP servers"). Not covered: global rules, skills, nested rules files, @rules mentions.
