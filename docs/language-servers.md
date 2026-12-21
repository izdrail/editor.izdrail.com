# Independent LSP and server registry

Base: editor.izdrail.com main efc6f3d. No PSP/catalog/WASI restoration. Lexilla
highlighting and the data-only themes/icons marketplace are unchanged.

Restores completion + completion resolve, hover, go-to-definition and pushed
diagnostics through the existing app/RPC UI. Uses stdio Content-Length JSON-RPC,
UTF-16 positions, initialize/initialized, didOpen, versioned didChange, didSave,
didClose and bounded shutdown/reaping. Incremental servers receive a full-document
replacement with the correct old UTF-16 range, not an invalid un-ranged Full change.
Request timeout is 20 seconds; failed-server start retries have a 30-second backoff.
Dead servers reopen retained documents on the next action. Closing the last editor
for a file sends didClose, and versioned stale diagnostics are ignored by the app.

## Registry

Global `language-servers.toml` is created in the editor config directory on first
proxy initialization. Project settings cannot provide commands or npm install
specifications. Restart the workspace after editing this file. Config:

```toml
enabled = true
phpactor-opt-in = false
auto-install = true

[servers.custom]
languages = ["php"]
command = "/path/to/server"
args = ["--stdio"]
enabled = true
initialization-options = {}
packages = []
```

The seeded registry covers npm-managed TypeScript/JavaScript, Python (Pyright),
HTML, CSS/SCSS/Less and JSON/JSONC. Rust (rust-analyzer), Go (gopls) and PHP
(phpactor language-server) are command-managed. PHP is disabled until explicitly
opted in; phpactor has a pinned managed-phar fallback described below.
An entry for the stock `phpactor` command that omits `args` is backfilled to
`["language-server"]` on load: a bare `phpactor` invocation prints usage and
exits instead of serving LSP (item 384). Custom commands keep their own args.
Custom commands/languages/options are supported. If multiple entries claim a
language, the enabled server with the highest `priority` wins, with ties broken
alphabetically. It is one server per language, not multi-server aggregation.

phpactor starts only when a folder is open (item 385): without a workspace it
would resolve the proxy's working directory as its project root and index or
die there, so the proxy refuses to spawn it for single files and shows a
one-time "open a folder" message instead. There is deliberately no fallback
to the file's parent directory - nothing outside the opened folder is ever
indexed. Servers that legitimately support single files (rust-analyzer,
gopls, the npm-managed servers) are unaffected.

Managed npm packages have pinned versions. Install location is the editor data
folder's language-servers/<server>/, never the project. Missing or changed pinned
packages install lazily on first use. Install uses --ignore-scripts, --engine-strict,
no audit/fund, a 180-second timeout, staging/rollback and a per-server lock.
Package list fingerprints cause version changes to reinstall on next workspace
restart. Remove a server directory manually to uninstall managed binaries.
No server install/update UI, universal binary downloader, signature verification,
background update watcher or installed-system-server updater is claimed.
Node.js/npm must exist on PATH; seeded TypeScript server requires Node >=22.22.2.
Managed npm launch is Linux/macOS only in this version. Windows needs direct
commands such as node.exe plus the server script path; npm .cmd shims are not
silently executed through a shell. Remote workspaces install/run on the proxy host.

## TSZ (experimental TypeScript server)

Gravity uses `typescript-language-server` by default. To try
[TSZ](https://github.com/tsz-org/tsz), install the native `tsz-lsp` executable
from the [official release](https://github.com/tsz-org/tsz/releases/tag/v0.1.75)
for your platform and verify the archive SHA-256 listed on the release page.
Use the language server (`tsz-lsp`), not the compiler (`tsz`). Gravity does not
download, verify, update or bundle it. Install only a binary you trust: it runs
with the editor's permissions and can read your workspace.

In the global `language-servers.toml`, edit the disabled `[servers.tsz]` block
or add it if your config predates the preset. Use the absolute path to your
executable, or keep `command = "tsz-lsp"` if it is on the editor's `PATH`.
For a remote workspace, install and configure it on the proxy host. Restart the
workspace after the change.

```toml
[servers.tsz]
languages = ["typescript", "typescriptreact"]
command = "/absolute/path/to/tsz-lsp"
args = []
enabled = true
priority = 10
packages = []
```

This selects TSZ for `.ts` and `.tsx`; `.js` and `.jsx` keep their existing
server. Leave `[servers.typescript]` enabled. A custom entry with higher priority
can still win. If TSZ is missing or fails to start, Gravity does not silently
substitute another server. To restore the default, set `enabled = false` under
`[servers.tsz]` and restart the workspace.

Treat TSZ as experimental. In Linux testing of v0.1.75, same-file type errors
worked, but the server missed an imported-property type error that its compiler
caught in a NodeNext project. Member completion and cross-file go-to-definition
also fell short in that fixture. This is a language-server choice, not a change
to highlighting, builds, or PHP.

## PHPantom (default PHP provider)

PHPantom (https://github.com/PHPantom-dev/phpantom_lsp, MIT) is the built-in,
enabled-by-default PHP and Blade language server. Why: standalone Rust binary
that speaks stdio LSP, needs no PHP, Composer or VS Code to run, embeds the PHP
stubs, understands Composer autoloading, generics/`@template`, array shapes,
Laravel/Blade and Symfony/Twig, and indexes in the background.

- Version: pinned to 1.0.0 (tag commit 1a33211). Platforms: Linux and macOS
  (x86_64, aarch64) and Windows (x86_64, aarch64). Other platforms: set
  `command` of the `phpantom` entry to your own `phpantom_lsp`.
- Install: downloaded on first use from the official GitHub release into the
  editor data folder (`language-servers/phpantom/`). The archive and the
  extracted executable are both checked against pinned SHA-256 values before
  anything is written or run, and the executable is re-hashed on every launch.
  A failed check or download shows an error and starts nothing. No other
  provider is substituted. With `auto-install = false` nothing is downloaded.
- Updates: only by changing the pin in a new editor release. PHPantom's own
  self-update is never invoked and PATH is not searched for the stock entry.
- Workspace: only started when a folder is open. PHPantom 1.0.0 has no trust
  option. It auto-detects and runs project tools (PHPStan, PHPCS, PHPMD, Mago,
  Pint, php-cs-fixer, phpcbf) from the opened repository's `vendor/bin`, which
  executes project code, and a project's own `.phpantom.toml` can set those
  commands. Open only projects you trust. The editor has no workspace-trust
  gate for this yet.
- Disable: set `enabled = false` in `[servers.phpantom]` of
  `language-servers.toml` and restart the workspace. PHP then goes to the next
  enabled server (`php` = phpactor needs `phpactor-opt-in = true`,
  `laravel-lsp`, `intelephense` or a custom entry). If none is enabled there is
  no PHP language server and the editor says so; nothing is substituted.
- Priority: `priority` (default 0) orders enabled servers for one language,
  highest first; PHPantom is 100. To use another PHP provider, disable
  PHPantom (or give that entry a higher priority).
- Upgrading: an existing `language-servers.toml` without a `phpantom` entry is
  not switched. PHPantom is added disabled when another PHP server is already
  enabled, otherwise enabled.
- Editor features wired today: completion, hover, go to definition and
  diagnostics. PHPantom also offers references, rename, symbols, code actions,
  semantic tokens and more, which need editor client work (not done yet).
- Troubleshooting: failures appear as a "Language server" message; details in
  the editor log (`phpantom` lines). Delete `language-servers/phpantom/` to
  force a clean reinstall.

## Execution boundary

Language servers are native third-party programs, not data packages. They may
read/index the workspace and some can execute project code. This task deliberately
reintroduces that opt-in product capability. Disable the registry (`enabled=false`)
to prevent launch, or disable auto-install to require already installed servers.
The global registry is trusted user configuration; do not populate it from
untrusted repositories. npm lifecycle scripts are suppressed, but server code and
npm dependencies are still executable. No WASM/Volt execution path is reopened.

The manager serializes lifecycle/document changes/requests, keeping proxy file IO
responsive but allowing one slow server request/install to delay other language
service work. No request coalescing, per-server parallel workers or user cancel UI
is implemented. Workspace/applyEdit and arbitrary process/debugger host requests
are rejected; dynamic capability registration, semantic tokens, symbols, rename,
formatting, references, code actions, pull diagnostics and advanced IDE features
remain unsupported, not falsely advertised. Existing local folding is unchanged.

Installation is not crash-atomic: rename rollback preserves old state on normal
errors, but an unexpected process crash may leave a hidden backup/stale lock.
Registry packages are fetched from npm, not the Microsoft marketplace. The
editor's themes/icons installer remains a separate data-only trust boundary.

## Verified

- Workspace cargo check passes.
- Proxy lib suite: 24 pass, 3 explicit network/real-server tests ignored.
- Core/RPC and non-app workspace suites/doctests pass.
- App lib test executable: 23 pass, 1 explicit real-theme smoke ignored. It was
  built with `cargo rustc -p lapce-app --lib --profile test -- -C link-arg=-Wl,--threads=1`
  to avoid the default link resource limit, then executed directly.
- Mock end-to-end dispatcher completion/hover/definition/diagnostics test passes.
- Explicit pinned npm auto-install of Pyright into a temporary directory passes.
- Explicit real Pyright completion, hover, definition and diagnostics receipt passes.
- No installations were made into the user's profile for tests.

Final ordinary GUI binary build and interactive/visual smoke test are NOT verified
in this workspace: the normal app build hit the runtime limit/filesystem I/O stall.
The host lane must run the full ordinary build/test gate and GUI smoke before
shipping. All tests above refer to Linux. macOS/Windows behavior needs testing.

Sources inspected:
- https://github.com/izdrail/editor.izdrail.com (main efc6f3d)
- Old fork parent of 4b0dce2, lsp.rs/psp.rs/catalog coupling inspected locally.
- https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/
- https://github.com/microsoft/pyright
- https://github.com/typescript-language-server/typescript-language-server
- https://github.com/hrsh7th/vscode-langservers-extracted
- https://registry.npmjs.org/pyright/latest
- https://registry.npmjs.org/typescript-language-server/latest
- https://registry.npmjs.org/typescript/latest
- https://registry.npmjs.org/vscode-langservers-extracted/latest
- Existing private research/vscode-extensions-lapce/README.md and
  04-options-ranked.md retrieved from https://github.com/izdrail/research.izdrail.com.

## PHP (phpactor)

PHP semantic services are strictly opt-in. New registries seed `servers.php.enabled = false`.
The separate top-level `phpactor-opt-in` flag defaults to false even when an older
registry already has `servers.php.enabled = true`. Opening a PHP/Blade file does
not download or launch phpactor until both switches are explicitly enabled.
Offline PHP/Blade highlighting and local completion/hover/navigation stay available.

To opt in, edit the global `language-servers.toml` and restart the workspace:

```toml
# Top level, before any [servers.*] table:
phpactor-opt-in = true

[servers.php]
languages = ["php", "blade"]
command = "phpactor"
args = ["language-server"]
enabled = true
packages = []
initialization-options = { "language_server.code_action_outsource" = false }
```

Set either switch false to stop future phpactor launches after a workspace restart.
This consent flag gates the exact `phpactor` command, including renamed registry
entries. Explicit custom server commands keep their configured enabled state.

Once opted in, the stock `php` entry runs `phpactor language-server`. If `phpactor` is on PATH it
is used as is. If not, and `php` is on PATH, the editor downloads the pinned
phpactor 2026.10.07.0 phar from the phpactor GitHub release into
`language-servers/phpactor/` under the editor data directory, checks its SHA-256
(`b28bf616...bdb16b`), and runs `php phpactor.phar language-server`. A phar that
fails the hash check is never run. `auto-install = false` disables the download.
With no `php` binary the server is skipped quietly (one log line, no popup).
Setting `command` to anything other than `phpactor` (for example an absolute path)
keeps your own server, with no fallback. Not verified: phpactor's PHP version and
extension requirements on a given machine.

## Laravel (laravel-lsp)

The seeded, disabled `laravel-lsp` entry is the official Laravel language server
(laravel/lsp, MIT): completions, hover, diagnostics, document links, definitions
and code actions for routes, views and Blade, translations, config, env,
middleware, Inertia, Livewire, policies, container bindings, validation rules,
controller actions and Eloquent completions - the framework awareness phpactor
does not have. It is one server per language, so it replaces phpactor for
`php`/`blade` when enabled; it does not run alongside it.

To switch, edit the global `language-servers.toml` and restart the workspace:

```toml
[servers.laravel-lsp]
languages = ["php", "blade"]
command = "laravel-lsp"
args = []
enabled = true
requires-laravel = true
initialization-options = { phpEnvironment = "auto", pestGenerateDocBlocks = false }
packages = []

[servers.php]
# ... keep the rest of the phpactor entry, but disable it:
enabled = false
```

If both entries are enabled, `laravel-lsp` (alphabetically first) serves PHP and
Blade inside Laravel projects and phpactor still serves them everywhere else -
the `requires-laravel` gate falls through to the next enabled entry, so this
combo is a valid "laravel-lsp where possible, phpactor otherwise" setup.

Gating reuses the static LexLaravel project detection: an `artisan` file or a
`composer.json` requiring `laravel/framework` at the nearest project root above
the workspace. The server launches with that detected root as its working
directory and rootUri, not a parent folder. The probe result is cached for 60
seconds. Outside a Laravel project the server is never downloaded or started.

If `laravel-lsp` is on PATH (for example from `composer global require
laravel/lsp`) it is used as is. Otherwise the editor downloads the pinned
v0.0.32 self-contained binary for the current platform (x64/arm64 Linux, x64/
arm64 macOS, x64 Windows) from the laravel/lsp GitHub release into
`language-servers/laravel-lsp/` under the editor data directory, checks its
SHA-256, marks it executable and runs it with no arguments (its default command
is `lsp`, stdio). A binary that fails the hash check is never run.
`auto-install = false` disables the download. The binary bundles its own PHP
runtime, so unlike phpactor no `php` is needed to launch the server itself.

Defaults sent in `initializationOptions`: `phpEnvironment: "auto"` (the server
picks herd/valet/sail/lando/ddev/local itself) and `pestGenerateDocBlocks:
false` (that feature writes helper files under `storage/`). The server resolves
`phpCommand` to `["php"]` on its own; override either key in the entry to change
them. Feature requests shell out to the project's own PHP, so routes/config/
Eloquent awareness needs `php` plus `vendor/` installed in the project; the
initialize handshake itself needs neither. Verified against v0.0.32: initialize
over stdio returns completion/definition/hover/codeAction/documentLink and sync
capabilities, logs INFO to stderr. The release is young (v0.0.x) and pinned on
purpose; bump the version and all five digests together after checking a new
release.

## Native PHP fallback and optional Intelephense preset (P6)

The disabled `intelephense` preset runs a user-installed `intelephense --stdio`.
It has no managed packages and never downloads or redistributes the server.
Enable only one PHP server. For Phpactor, enable `servers.php` and set
`phpactor-opt-in = true`; for Intelephense, leave Phpactor disabled and enable
`servers.intelephense`. Existing global configs can add the entry explicitly:

```toml
[servers.intelephense]
languages = ["php"]
command = "intelephense"
args = ["--stdio"]
enabled = true
packages = []
```

Licensing checked against upstream sources on 2026-11-26: Phpactor's MIT
license is https://raw.githubusercontent.com/phpactor/phpactor/master/LICENSE .
Intelephense's package identifies itself as proprietary and points to its
LICENSE.txt, https://www.npmjs.com/package/intelephense . Its end-user freemium
model is described at https://intelephense.com/ . This change provides only
configuration, not an Intelephense binary, licence or entitlement. No new
third-party dependency is introduced by P5/P6. The pinned tree-sitter-php grammar
is MIT, as recorded in its package manifest; it shares the existing runtime.

The offline protocol recovery test uses a mock PHP stdio server, deliberately
crashes it, then verifies next-request restart, new server identity and reopened
document content. Completion tests verify native-only, recovered server metadata
winning duplicate rows, and native fallback after server rows disappear. These
are protocol/pipeline tests, not claims that proprietary server binaries were
installed or licensed during CI. GUI checks run with PHP LSP absent.
