# Proposal: per-language overrides for smart-editing settings

Status: design proposal only, no code. Written 9 December 2026. Not built until the owner asks for it.

## Problem

Six smart-editing settings are flat keys under `[editor]` (`auto-close-brackets`, `auto-close-quotes`, `skip-existing-closing`, `smart-enter`, `smart-indent`, `auto-surround`; defaults in `defaults/settings.toml`, struct in `lapce-app/src/config/editor.rs`). One value applies to every file. A user who wants quote pairing off in Markdown or Smart Enter off in plain text cannot say so.

## Proposed shape

An optional table per language id, same key names, only the keys the user sets:

```toml
[editor.language.markdown]
auto-close-quotes = false

[editor.language.php]
smart-enter = true
```

Resolution order for a given document: language override, then the flat `[editor]` value, then the built-in default. A missing key never falls back to a language-specific built-in, so existing configs behave exactly as today.

## Design points to settle first

1. Language id source: use the id the document already carries for syntax and LSP selection (`LapceLanguage`), including Blade, Vue and mixed templates. Do not infer from file extension in a second place.
2. Mixed files: the override applies by file language, not by region. Region-aware pairing already comes from the lexer snapshot and stays separate.
3. Storage type: `HashMap<String, SmartEditingOverrides>` with `Option<bool>` fields, parsed through the existing settings loader, so unknown keys and languages are ignored with one diagnostic, not an error.
4. Live reload: the existing live-reload tests for the flat keys are the template. Add the same disabled-mode and reload tests per override.
5. Call sites: the editing core reads the flat flags in one place (`lapce-app/src/doc.rs` routes to the vendored action). Resolve the effective flags once per edit there, so the vendored Floem core needs no change.
6. Settings UI: show overrides as a per-language section only after the flat controls are accepted at runtime (UX-012 in `ui-ux-audit.md`).

## Tests when built

Default-only config unchanged; override wins over flat value in both directions; unknown language ignored; override survives live reload; multi-caret edits use one resolved set per document.

## Out of scope

Per-project overrides, per-region overrides, and any change to the lexer context policy.
