# Agent Planning

Open **Agent Planning** from the bottom panel or run **Open Agent Planning** from the command palette after opening a workspace. Create a Goal, Intent, Issue, Hint, or Digest with a task name and a title. Reuse a task name to keep entries in the same stream. An entry's task button narrows the feed to that stream. Use **Clear task filter** to return to all tasks.

Search matches entry text, type, status, task name and `#ID`. Filter by type or status (for example, choose **Blocked** to triage a stream), sort newest or oldest first, and move between pages. Expand **Details** to read the note and update its planning status. Use **Edit entry** to correct its text, type, status, or task without changing its original ID or timestamp. A Done status is manually recorded, not proof a model or verification command ran. Refresh to pick up changes from another window.

Planning entries are kept in the editor's local per-workspace state, outside the project. They are not included in commits, do not create GitHub issues, and aren't sent to a model or synchronised to another machine. This is separate from Chat, the live Runs view and `/goal`. Planner content never starts an agent or runs a command.

## Verification checklist

- Open from the palette and bottom panel, including an existing customised layout. Check older layouts add the panel exactly once without switching the active panel.
- Create entries of each type; test an empty title and an oversized note. Type through fields with Tab and Shift+Tab. Verify Escape and other shortcuts do not send planning text to the editor buffer.
- Search by text and ID, select a task stream, clear both filters, reverse the sort, and exercise pagination using 21 or more entries. Update a status and confirm reopening the workspace preserves all entries. Check a second workspace starts with its own feed.
- Check Dark and Light at a wide and narrow panel width, including focus, contrast, wrapping, and scrolling. Check a malformed state file causes an actionable error and never gets overwritten by clicking Save or Update.
- Keep actual app runtime evidence separate from isolated model/component tests. No new CI triggers are needed.
