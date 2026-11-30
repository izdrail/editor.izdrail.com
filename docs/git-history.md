# Git: history palette (item 172)

Command palette: **Git: Show History** (`palette.git_log`) lists the
last 200 commits (`<short sha> <subject> (<author>, <relative>)`,
parsed from `git log` with a U+001F field separator so subjects are
never mangled). Selecting an entry runs `git show --format=fuller
<sha>` off the UI thread and opens the result in a scratch editor with
diff syntax highlighting; output is capped at 512 KB
(`clip_show_output`) so a mass-rename commit cannot swamp a buffer.

The `git log` fetch is synchronous at palette open - bounded and
normally tens of milliseconds, but on a cold cache it blocks the
palette briefly. An async fill (the references-lane signal pattern)
is the known follow-up. Scratch tabs are the standard untitled-N lane;
named scratch sources are another follow-up.

## File history and compare (parity row 19, v1)

Two more read-only palette commands, same scratch-editor lane:

- **Git: File History** (`palette.git_file_log`) lists the commits that
  touched the active file (`git log --follow`, 200 max). Selecting one
  opens `git show --format=fuller <sha> -- <path>`, so only that file's
  change is shown. It lists nothing when the active editor is not a
  file inside the open folder.
- **Git: Compare With Branch or Tag** (`palette.git_compare`) lists the
  branches and tags already loaded by source control. Selecting one
  opens `git diff <ref> --`: tracked-file changes between that ref and
  the working tree, or a "No differences" note.

Both only read. A sha must be hex and a ref comes from the lists and
must not start with `-` or contain spaces or control characters
(`is_safe_sha`, `is_safe_ref`); the git commands take them as argv, no
shell. Output is capped at 512 KB like Git: Show History. Not in v1:
a panel, side-by-side view of a past version, a commit graph,
untracked files in the compare diff, or anything that writes.
