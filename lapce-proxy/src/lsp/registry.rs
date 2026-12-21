//! Global-only server configuration. Project files cannot introduce install commands.
use anyhow::{Context, Result, ensure};
use lapce_core::directory::Directory;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, path::PathBuf, process::Command};
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Server {
    pub languages: Vec<String>,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
    /// Only offer this server inside a detected Laravel project: artisan at
    /// the nearest project root or a composer.json requiring
    /// laravel/framework. Gated-out servers fall through to the next enabled
    /// entry for the language.
    pub requires_laravel: bool,
    pub initialization_options: Value,
    pub packages: Vec<String>,
    /// Higher wins when several enabled servers claim a language. Ties fall
    /// back to alphabetical order. The built-in PHPantom provider uses 100 so
    /// that, while it is enabled, it is the single PHP provider; disabling it
    /// hands PHP back to the next enabled server (provider policy, one
    /// server per language).
    pub priority: i32,
}
impl Default for Server {
    fn default() -> Self {
        Self {
            languages: vec![],
            command: String::new(),
            args: vec![],
            enabled: true,
            requires_laravel: false,
            initialization_options: serde_json::json!({}),
            packages: vec![],
            priority: 0,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Registry {
    pub enabled: bool,
    /// Separate consent gate: old auto-generated enabled PHP entries are not
    /// proof that the user opted into running phpactor.
    pub phpactor_opt_in: bool,
    pub auto_install: bool,
    pub servers: HashMap<String, Server>,
}
impl Default for Registry {
    fn default() -> Self {
        let mut servers = HashMap::new();
        for (name, languages, command, args, packages) in [
            (
                "typescript",
                vec![
                    "javascript",
                    "javascriptreact",
                    "typescript",
                    "typescriptreact",
                ],
                "typescript-language-server",
                vec!["--stdio"],
                vec!["typescript-language-server@6.0.2", "typescript@7.0.2"],
            ),
            (
                "python",
                vec!["python"],
                "pyright-langserver",
                vec!["--stdio"],
                vec!["pyright@1.1.414"],
            ),
            (
                "html",
                vec!["html"],
                "vscode-html-language-server",
                vec!["--stdio"],
                vec!["vscode-langservers-extracted@4.10.0"],
            ),
            (
                "css",
                vec!["css", "scss", "less"],
                "vscode-css-language-server",
                vec!["--stdio"],
                vec!["vscode-langservers-extracted@4.10.0"],
            ),
            (
                "json",
                vec!["json", "jsonc"],
                "vscode-json-language-server",
                vec!["--stdio"],
                vec!["vscode-langservers-extracted@4.10.0"],
            ),
            ("rust", vec!["rust"], "rust-analyzer", vec![], vec![]),
            ("go", vec!["go"], "gopls", vec![], vec![]),
            (
                "php",
                vec!["php", "blade"],
                "phpactor",
                vec!["language-server"],
                vec![],
            ),
        ] {
            let initialization_options = if name == "php" {
                // Run code actions in-process (item 383). Phpactor's default
                // outsources each codeAction to a spawned process killed after
                // 5s; a timeout yields a silent empty result and a crash a
                // JSON-RPC error, both indistinguishable from "no actions".
                serde_json::json!({
                    "language_server.code_action_outsource": false,
                })
            } else {
                serde_json::json!({})
            };
            servers.insert(
                name.into(),
                Server {
                    languages: languages.into_iter().map(str::to_owned).collect(),
                    command: command.into(),
                    args: args.into_iter().map(str::to_owned).collect(),
                    packages: packages.into_iter().map(str::to_owned).collect(),
                    initialization_options,
                    enabled: name != "php",
                    ..Server::default()
                },
            );
        }
        // Experimental native TypeScript provider. Explicitly enabling it
        // selects TSZ for TS/TSX without affecting the stock JS/JSX routes.
        // This is a direct command: nothing is downloaded or bundled.
        servers.insert(
            "tsz".into(),
            Server {
                languages: vec!["typescript".into(), "typescriptreact".into()],
                command: "tsz-lsp".into(),
                enabled: false,
                priority: 10,
                ..Server::default()
            },
        );
        // Official Laravel language server. Both PHP servers are opt-in.
        // Choose and enable a server in
        // language-servers.toml (docs/language-servers.md). Self-contained
        // managed binary, so no php is needed to run the server itself.
        servers.insert(
            "laravel-lsp".into(),
            Server {
                languages: vec!["php".into(), "blade".into()],
                command: "laravel-lsp".into(),
                enabled: false,
                // Above PHPantom: an explicit opt-in wins in Laravel projects.
                priority: 200,
                requires_laravel: true,
                initialization_options: serde_json::json!({
                    "phpEnvironment": "auto",
                    "pestGenerateDocBlocks": false,
                }),
                ..Server::default()
            },
        );
        // PHPantom: the default PHP language server. Enabled by default and
        // launched from a pinned, hash-verified managed download (never from
        // PATH, never self-updating). PHPantom 1.0.0 has no trust option: it
        // can run project tools (PHPStan, PHPCS, PHPMD, Mago, formatters) found
        // in the opened repository's vendor/bin, which executes project code.
        // See docs/language-servers.md.
        servers.insert(
            "phpantom".into(),
            Server {
                languages: vec!["php".into(), "blade".into()],
                command: PHPANTOM_COMMAND.into(),
                enabled: true,
                priority: 100,
                initialization_options: serde_json::json!({}),
                ..Server::default()
            },
        );
        // Configuration only. Proprietary server is never installed/bundled.
        servers.insert(
            "intelephense".into(),
            Server {
                languages: vec!["php".into()],
                command: "intelephense".into(),
                args: vec!["--stdio".into()],
                enabled: false,
                packages: vec![],
                ..Default::default()
            },
        );
        Self {
            enabled: true,
            phpactor_opt_in: false,
            auto_install: true,
            servers,
        }
    }
}
fn command_exists(command: &str) -> bool {
    let path = std::path::Path::new(command);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&paths).any(|dir| {
        exts.iter()
            .any(|ext| dir.join(format!("{command}{ext}")).is_file())
    })
}
/// Pinned phpactor release. Bump all three together after checking the new
/// asset's digest on the GitHub release page.
pub const PHPACTOR_VERSION: &str = "2026.10.07.0";
const PHPACTOR_URL: &str = "https://github.com/phpactor/phpactor/releases/download/2026.10.07.0/phpactor.phar";
const PHPACTOR_SHA256: &str =
    "b28bf6166e016d539fc2f2aec18ef918b12590e436a6f1ccbdf30b5bbdbdb16b";
fn phpactor_phar() -> Option<PathBuf> {
    Some(
        Directory::data_local_directory()?
            .join("language-servers")
            .join("phpactor")
            .join(format!("phpactor-{PHPACTOR_VERSION}.phar")),
    )
}
/// The stock registry entry (command `phpactor`, no packages). When that
/// command is not on PATH the editor falls back to the managed phar. Any other
/// command, such as a user override, is launched exactly as configured.
fn is_phpactor_default(server: &Server) -> bool {
    server.command == "phpactor"
        && server.packages.is_empty()
        && server.args == ["language-server"]
}
/// Pinned laravel-lsp release (the official Laravel language server). Bump
/// the version and every platform digest together after checking the new
/// assets on the GitHub release page.
pub const LARAVEL_LSP_VERSION: &str = "0.0.32";
const LARAVEL_LSP_X64_LINUX_SHA256: &str =
    "6ff952fa518d8b304fb8a4f8ddd18c3d67358a7fde38358066e5f3e611ea96cf";
const LARAVEL_LSP_ARM64_LINUX_SHA256: &str =
    "fadf14d1e63ba57b72ec43e5ec5b421e284b4595647d1a2b2c2ea3adea942a4c";
const LARAVEL_LSP_X64_DARWIN_SHA256: &str =
    "6894b04d505c9556a59363407bd40da45f60540fb061df8046e52299082962ec";
const LARAVEL_LSP_ARM64_DARWIN_SHA256: &str =
    "61574921e252f477151efc4c6b714bf8175d33e3a0da95ae9bc2a9fd02b69765";
const LARAVEL_LSP_X64_WIN32_SHA256: &str =
    "29880d0d331f82a5af2dfb23d932ee0058bf84c468feb7b70ed0f3888c15c00b";
/// Release asset suffix and digest for this platform, when laravel ships one.
fn laravel_lsp_asset() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => Some(("x64-linux", LARAVEL_LSP_X64_LINUX_SHA256)),
        ("aarch64", "linux") => {
            Some(("arm64-linux", LARAVEL_LSP_ARM64_LINUX_SHA256))
        }
        ("x86_64", "macos") => Some(("x64-darwin", LARAVEL_LSP_X64_DARWIN_SHA256)),
        ("aarch64", "macos") => {
            Some(("arm64-darwin", LARAVEL_LSP_ARM64_DARWIN_SHA256))
        }
        ("x86_64", "windows") => {
            Some(("x64-win32.exe", LARAVEL_LSP_X64_WIN32_SHA256))
        }
        _ => None,
    }
}
fn laravel_lsp_binary() -> Option<PathBuf> {
    let extension = if cfg!(windows) { ".exe" } else { "" };
    Some(
        Directory::data_local_directory()?
            .join("language-servers")
            .join("laravel-lsp")
            .join(format!("laravel-lsp-{LARAVEL_LSP_VERSION}{extension}")),
    )
}
/// The stock registry entry (command `laravel-lsp`, no packages). When that
/// command is not on PATH the editor falls back to the managed binary. Any
/// other command, such as a user override, is launched exactly as configured.
fn is_laravel_lsp_default(server: &Server) -> bool {
    server.command == "laravel-lsp"
        && server.packages.is_empty()
        && server.args.is_empty()
}
/// Enable or disable one server in the global language-servers.toml. A legacy
/// registry is upgraded (PHPantom seeded) first, so the user's choice is
/// stored for good.
pub fn set_server_enabled(name: &str, enabled: bool) -> Result<()> {
    let path = Directory::config_directory()
        .context("No config directory")?
        .join("language-servers.toml");
    let mut registry = Registry::load()?;
    registry.write_enabled(&path, name, enabled)
}
/// Stock command that selects the managed PHPantom binary. It is a marker,
/// not a PATH lookup: a user who wants their own build sets `command` to a
/// path in language-servers.toml.
pub const PHPANTOM_COMMAND: &str = "phpantom_lsp";
/// Pinned PHPantom release (https://github.com/PHPantom-dev/phpantom_lsp,
/// tag 1.0.0, commit 1a33211, MIT). Bump the version and every digest
/// together, after checking the new release assets. `archive` is the SHA-256
/// of the downloaded .tar.gz/.zip; `binary` is the SHA-256 of the extracted
/// executable, which is re-checked on every launch.
pub const PHPANTOM_VERSION: &str = "1.0.0";
struct PhpantomAsset {
    target: &'static str,
    archive: &'static str,
    binary: &'static str,
}
fn phpantom_asset() -> Option<PhpantomAsset> {
    let (target, archive, binary) = match (std::env::consts::ARCH, std::env::consts::OS)
    {
        ("x86_64", "linux") => (
            "x86_64-unknown-linux-gnu",
            "1fffb616066988a3f5fd17cf012c5f79ce5b6c2dfaee62960839607299fc2906",
            "c70c8331e761d5939b46d8d2566f1f3bbe53adc6c670dcb6e390abbae6e035eb",
        ),
        ("aarch64", "linux") => (
            "aarch64-unknown-linux-gnu",
            "a95fb1cea746992f2b8570e1b7f4f6a5fdf0a294ebe7a9e891252c2a835ff326",
            "99e68915f13ddeeaec03c647d5f35190a27c8366d9c0dcad71b8e351df78d0d8",
        ),
        ("x86_64", "macos") => (
            "x86_64-apple-darwin",
            "c2557cb0fce25984ed2bd0517eb6563f9ae62adc9b0f7f343f07293265516d1c",
            "22bbda0e1cb2c074ea4e8b24da7a2c583d250deb9c28c6ee41069080685e8442",
        ),
        ("aarch64", "macos") => (
            "aarch64-apple-darwin",
            "9c4739327f822f4f3bde4706b722850da2217cb754292ac2dbbfd93ada282543",
            "f6b635e68adf2a96f4415d25759259dd87580eb55c8649dafc6c91415e060729",
        ),
        ("x86_64", "windows") => (
            "x86_64-pc-windows-msvc",
            "372b84576c4cf6de2f27a5b2194fb4323e6202e51c105b5cd55a28327ed58e92",
            "32d364fcd7407b1407c0f6b60676f9ac41e563ddd3a58f174e3a688b242a8d8b",
        ),
        ("aarch64", "windows") => (
            "aarch64-pc-windows-msvc",
            "5f8b11e534a496d0fb2b860baa8d54eff282fb7b81ceceef4fa08971cf609c88",
            "b5a8aadbf25a276da34e964b305aba7ab41229706a57d21b5d4b5356353ee502",
        ),
        _ => return None,
    };
    Some(PhpantomAsset { target, archive, binary })
}
fn phpantom_binary() -> Option<PathBuf> {
    let extension = if cfg!(windows) { ".exe" } else { "" };
    Some(
        Directory::data_local_directory()?
            .join("language-servers")
            .join("phpantom")
            .join(format!("phpantom_lsp-{PHPANTOM_VERSION}{extension}")),
    )
}
/// The stock registry entry (command `phpantom_lsp`, no args or packages).
/// Only this shape is served from the managed, hash-verified binary; any other
/// command, such as a user override, is launched exactly as configured.
pub(crate) fn is_phpantom_default(server: &Server) -> bool {
    server.command == PHPANTOM_COMMAND
        && server.packages.is_empty()
        && server.args.is_empty()
}
/// Pull the single executable out of a release archive in memory. Entry
/// paths are only matched by file name and never used to write anything, so
/// a hostile archive cannot escape the install directory.
fn extract_phpantom(archive: &[u8], windows: bool) -> Result<Vec<u8>> {
    use std::io::Read;
    const LIMIT: u64 = 128 * 1024 * 1024;
    let wanted = if windows { "phpantom_lsp.exe" } else { "phpantom_lsp" };
    let mut out = Vec::new();
    if windows {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))
            .context("PHPantom archive is not a valid zip")?;
        let mut file = zip
            .by_name(wanted)
            .context("PHPantom archive has no phpantom_lsp.exe")?;
        file.by_ref().take(LIMIT + 1).read_to_end(&mut out)?;
    } else {
        let decoder = flate2::read::GzDecoder::new(archive);
        let mut tar = tar::Archive::new(decoder);
        let mut found = false;
        for entry in tar.entries()? {
            let mut entry = entry?;
            let matches = entry.header().entry_type().is_file()
                && entry
                    .path()?
                    .file_name()
                    .is_some_and(|name| name == wanted);
            if matches {
                entry.by_ref().take(LIMIT + 1).read_to_end(&mut out)?;
                found = true;
                break;
            }
        }
        ensure!(found, "PHPantom archive has no phpantom_lsp executable");
    }
    ensure!(
        !out.is_empty() && out.len() as u64 <= LIMIT,
        "PHPantom executable has an invalid size"
    );
    Ok(out)
}
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn file_sha256(path: &std::path::Path) -> Result<String> {
    Ok(sha256_hex(&std::fs::read(path)?))
}
/// Process-lifetime cache for `phpantom_needs_install`: hashing the pinned
/// binary on every PHP sync is wasted work. Keyed by (path, mtime, len), so
/// an install or a swapped file invalidates it. The launch path re-hashes
/// regardless, so this never weakens verification.
static PHPANTOM_VERIFIED: std::sync::OnceLock<
    std::sync::Mutex<Option<(PathBuf, std::time::SystemTime, u64)>>,
> = std::sync::OnceLock::new();

/// The managed PHPantom binary at `binary` hashes to `expected`, consulting
/// the process-lifetime cache before re-hashing.
fn phpantom_binary_verified(binary: &std::path::Path, expected: &str) -> bool {
    let Ok(meta) = std::fs::metadata(binary) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let key = (
        binary.to_path_buf(),
        meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        meta.len(),
    );
    let cache = PHPANTOM_VERIFIED.get_or_init(|| std::sync::Mutex::new(None));
    if cache.lock().map(|c| c.as_ref() == Some(&key)).unwrap_or(false) {
        return true;
    }
    if file_sha256(binary).ok().as_deref() == Some(expected) {
        if let Ok(mut c) = cache.lock() {
            *c = Some(key);
        }
        return true;
    }
    false
}

/// The decision behind `Registry::phpantom_needs_install`, parameterized for
/// tests: auto-install off, no platform asset or no data directory never
/// installs; a missing or hash-mismatching binary does.
fn phpantom_needs_install_inner(
    auto_install: bool,
    binary: Option<PathBuf>,
    expected_hash: Option<&str>,
) -> bool {
    if !auto_install {
        return false;
    }
    let Some(expected) = expected_hash else {
        return false;
    };
    match binary {
        Some(binary) => !phpantom_binary_verified(&binary, expected),
        None => false,
    }
}

impl Registry {
    pub fn load() -> Result<Self> {
        let path = Directory::config_directory()
            .context("No config directory")?
            .join("language-servers.toml");
        if !path.exists() {
            let config = Self::default();
            std::fs::write(&path, toml::to_string_pretty(&config)?)?;
            return Ok(config);
        }
        let mut registry: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        registry.normalize_stock_args();
        registry.seed_phpantom();
        Ok(registry)
    }
    /// Persist one server's `enabled` flag to `path` (the global
    /// language-servers.toml) and swap the file in atomically, so a crash never
    /// leaves a half-written file. Unknown ids are rejected. Two windows
    /// writing at once can still lose one update (last writer wins).
    fn write_enabled(
        &mut self,
        path: &std::path::Path,
        name: &str,
        enabled: bool,
    ) -> Result<()> {
        let server = self
            .servers
            .get_mut(name)
            .with_context(|| format!("Unknown language server {name}"))?;
        server.enabled = enabled;
        // Edit only the one key when the file already has the entry, so
        // comments and hand-written formatting survive. Otherwise (the entry
        // comes from the built-in defaults) write the whole registry.
        let edited = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse::<toml_edit::Document>().ok())
            .and_then(|mut doc| {
                doc.get("servers")?.get(name)?;
                doc["servers"][name]["enabled"] = toml_edit::value(enabled);
                Some(doc.to_string())
            });
        let text = match edited {
            Some(text) => text,
            None => toml::to_string_pretty(&*self)?,
        };
        let dir = path.parent().context("Invalid language-servers.toml path")?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".language-servers-")
            .tempfile_in(dir)?;
        std::io::Write::write_all(&mut tmp, text.as_bytes())?;
        tmp.persist(path)?;
        Ok(())
    }
    /// An existing registry written before PHPantom was built in has no
    /// `phpantom` entry. Add it, but respect the user's earlier choice: if
    /// another PHP server is already enabled there, PHPantom is seeded
    /// disabled so an upgrade never silently replaces the provider they set
    /// up. A fresh registry (see `Default`) enables PHPantom.
    fn seed_phpantom(&mut self) {
        if self.servers.contains_key("phpantom") {
            return;
        }
        let other_php_enabled = self.servers.values().any(|server| {
            server.enabled
                && !server.command.is_empty()
                && (self.phpactor_opt_in || server.command != "phpactor")
                && server.languages.iter().any(|lang| lang == "php")
        });
        if let Some(mut seeded) = Self::default().servers.remove("phpantom") {
            seeded.enabled = !other_php_enabled;
            self.servers.insert("phpantom".into(), seeded);
        }
    }
    /// A config entry for the stock command-managed phpactor can omit `args`
    /// (the struct-level serde default fills `Vec::new`), and a bare
    /// `phpactor` invocation prints usage and exits instead of serving LSP
    /// (item 384). Backfill the canonical subcommand so an incomplete entry
    /// cannot silently break the spawn; custom commands are untouched. The
    /// match is on the stock command alone: `is_phpactor_default` pins
    /// `args == ["language-server"]`, which is exactly what is missing here.
    fn normalize_stock_args(&mut self) {
        for server in self.servers.values_mut() {
            if server.command == "phpactor"
                && server.packages.is_empty()
                && server.args.is_empty()
            {
                server.args = vec!["language-server".to_string()];
            }
        }
    }
    /// Highest-priority enabled server claiming the language, with ties
    /// broken alphabetically. Servers with `requires-laravel` are skipped
    /// outside a detected Laravel project so the next enabled entry can serve
    /// the file.
    pub fn server(
        &self,
        language: &str,
        laravel_project: bool,
    ) -> Option<(String, Server)> {
        if !self.enabled {
            return None;
        }
        let mut names = self.servers.keys().collect::<Vec<_>>();
        names.sort_by(|a, b| {
            self.servers[*b]
                .priority
                .cmp(&self.servers[*a].priority)
                .then_with(|| a.cmp(b))
        });
        names.into_iter().find_map(|name| {
            let server = &self.servers[name];
            (server.enabled
                && (self.phpactor_opt_in || server.command != "phpactor")
                && (!server.requires_laravel || laravel_project)
                && server.languages.iter().any(|lang| lang == language))
            .then(|| (name.clone(), server.clone()))
        })
    }
    /// True when launching this server cannot work and would only produce a
    /// spawn error: a directly configured command that is not on PATH, or the
    /// managed phpactor fallback without a usable `php` (or without the phar and
    /// permission to download it). Managed npm servers install on demand and
    /// are never reported missing here.
    pub fn is_missing(&self, server: &Server) -> bool {
        if !server.packages.is_empty() || server.command.is_empty() {
            return false;
        }
        if is_phpantom_default(server) {
            // Managed only: needs a build for this platform and either the
            // verified binary already on disk or permission to download it.
            return phpantom_asset().is_none()
                || (!self.auto_install
                    && !phpantom_binary().is_some_and(|p| p.is_file()));
        }
        if command_exists(&server.command) {
            return false;
        }
        if is_phpactor_default(server) {
            if !command_exists("php") {
                return true;
            }
            return !self.auto_install
                && !phpactor_phar().is_some_and(|p| p.is_file());
        }
        if is_laravel_lsp_default(server) {
            // The managed binary bundles its own runtime: no php needed.
            return !self.auto_install
                && !laravel_lsp_binary().is_some_and(|p| p.is_file());
        }
        true
    }
    pub fn command(&self, name: &str, server: &Server) -> Result<Command> {
        ensure!(!server.command.is_empty(), "Server command is empty");
        let executable = if !server.packages.is_empty() {
            ensure!(
                !cfg!(windows),
                "Managed npm servers currently support Linux/macOS only; configure a direct node command on Windows"
            );
            ensure!(
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "Invalid registry name"
            );
            let root = Directory::data_local_directory()
                .context("No data directory")?
                .join("language-servers")
                .join(name);
            let binary =
                root.join("node_modules")
                    .join(".bin")
                    .join(if cfg!(windows) {
                        format!("{}.cmd", server.command)
                    } else {
                        server.command.clone()
                    });
            ensure!(
                std::path::Path::new(&server.command).components().count() == 1,
                "Invalid managed server command"
            );
            let expected = serde_json::to_vec(&server.packages)?;
            let current = std::fs::read(root.join("editor-packages.json")).ok();
            if !binary.exists() || current.as_ref() != Some(&expected) {
                ensure!(
                    self.auto_install,
                    "Server is not installed and auto-install is disabled"
                );
                self.install(&root, server)?;
            }
            ensure!(
                binary.is_file(),
                "Installed package lacks server executable"
            );
            binary
        } else if is_phpantom_default(server) {
            let binary = self.ensure_phpantom()?;
            let mut command = Command::new(binary);
            command.args(&server.args);
            return Ok(command);
        } else if !command_exists(&server.command) && is_phpactor_default(server) {
            let phar = self.ensure_phpactor()?;
            let mut command = Command::new("php");
            command.arg(phar).args(&server.args);
            return Ok(command);
        } else if !command_exists(&server.command) && is_laravel_lsp_default(server)
        {
            let binary = self.ensure_laravel_lsp()?;
            let mut command = Command::new(binary);
            command.args(&server.args);
            return Ok(command);
        } else {
            PathBuf::from(&server.command)
        };
        let mut command = Command::new(executable);
        command.args(&server.args);
        Ok(command)
    }
    fn ensure_phpantom(&self) -> Result<PathBuf> {
        Self::ensure_phpantom_inner(self.auto_install)
    }
    /// True when starting the managed PHPantom needs an install first and
    /// this registry may do it. The manager runs the install off its own
    /// thread, so a slow download never blocks language-server work.
    pub fn phpantom_needs_install(&self) -> bool {
        phpantom_needs_install_inner(
            self.auto_install,
            phpantom_binary(),
            phpantom_asset().map(|asset| asset.binary),
        )
    }
    /// Download, verify and install the pinned PHPantom binary. Standalone,
    /// so the manager can run it off its own thread; the existing-hash fast
    /// path makes a completed install a no-op.
    pub fn install_phpantom() -> Result<PathBuf> {
        Self::ensure_phpantom_inner(true)
    }
    /// Install the pinned PHPantom binary into the managed directory (once).
    /// Order is fixed: download, check the archive SHA-256, extract in memory,
    /// check the executable SHA-256, only then write and mark it executable.
    /// A binary already on disk is re-hashed on every launch, so a damaged or
    /// swapped file is replaced, never run. No other source is consulted and
    /// PHPantom's own self-update is never invoked.
    fn ensure_phpantom_inner(auto_install: bool) -> Result<PathBuf> {
        let binary = phpantom_binary().context("No data directory")?;
        let asset = phpantom_asset().context(
            "No managed PHPantom build for this platform; set `command` of the phpantom entry in language-servers.toml to your own phpantom_lsp executable",
        )?;
        if binary.is_file()
            && file_sha256(&binary).ok().as_deref() == Some(asset.binary)
        {
            return Ok(binary);
        }
        ensure!(
            auto_install,
            "PHPantom is not installed and auto-install is disabled"
        );
        let dir = binary.parent().context("Invalid PHPantom directory")?;
        std::fs::create_dir_all(dir)?;
        let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
        let url = format!(
            "https://github.com/PHPantom-dev/phpantom_lsp/releases/download/{PHPANTOM_VERSION}/phpantom_lsp-{}.{extension}",
            asset.target
        );
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(300))
            .user_agent("editor.izdrail.com")
            .build()?;
        let response = client.get(&url).send()?;
        ensure!(
            response.status().is_success(),
            "PHPantom download failed: HTTP {}",
            response.status()
        );
        const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;
        ensure!(
            response.content_length().is_none_or(|len| len < MAX_DOWNLOAD),
            "PHPantom download too large"
        );
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(response, MAX_DOWNLOAD + 1),
            &mut bytes,
        )?;
        ensure!(
            (bytes.len() as u64) < MAX_DOWNLOAD,
            "PHPantom download too large"
        );
        ensure!(
            sha256_hex(&bytes) == asset.archive,
            "PHPantom download failed its SHA-256 check"
        );
        let executable = extract_phpantom(&bytes, cfg!(windows))?;
        ensure!(
            sha256_hex(&executable) == asset.binary,
            "PHPantom executable failed its SHA-256 check"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix(".phpantom-")
            .tempfile_in(dir)?;
        std::io::Write::write_all(&mut tmp, &executable)?;
        // Mark the temp file executable BEFORE the atomic persist: two
        // proxies (two windows) can install at once, and a racing reader
        // must never see a non-executable or half-written binary at the
        // final path. persist is a rename, and even a torn file would fail
        // the launch hash check and be replaced, never run.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                tmp.path(),
                std::fs::Permissions::from_mode(0o755),
            )?;
        }
        tmp.persist(&binary).with_context(|| {
            "Could not replace the managed PHPantom executable (on Windows it cannot be replaced while PHPantom is running; stop it and retry)"
        })?;
        Ok(binary)
    }
    /// Download the pinned phpactor.phar into the managed directory (once) and
    /// verify its SHA-256 before it is ever executed. A phar already on disk is
    /// re-hashed, so a damaged or swapped file is replaced, never run.
    fn ensure_phpactor(&self) -> Result<PathBuf> {
        let phar = phpactor_phar().context("No data directory")?;
        if phar.is_file()
            && file_sha256(&phar).ok().as_deref() == Some(PHPACTOR_SHA256)
        {
            return Ok(phar);
        }
        ensure!(
            self.auto_install,
            "phpactor is not installed and auto-install is disabled"
        );
        let dir = phar.parent().context("Invalid phpactor directory")?;
        std::fs::create_dir_all(dir)?;
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(180))
            .user_agent("editor.izdrail.com")
            .build()?;
        let response = client.get(PHPACTOR_URL).send()?;
        ensure!(
            response.status().is_success(),
            "phpactor download failed: HTTP {}",
            response.status()
        );
        let bytes = response.bytes()?;
        ensure!(
            bytes.len() < 64 * 1024 * 1024,
            "phpactor download too large"
        );
        ensure!(
            sha256_hex(&bytes) == PHPACTOR_SHA256,
            "phpactor download failed its SHA-256 check"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix(".phpactor-")
            .tempfile_in(dir)?;
        std::io::Write::write_all(&mut tmp, &bytes)?;
        tmp.persist(&phar)?;
        Ok(phar)
    }
    /// Download the pinned laravel-lsp server binary into the managed
    /// directory (once) and verify its SHA-256 before it is ever executed. A
    /// binary already on disk is re-hashed, so a damaged or swapped file is
    /// replaced, never run. The asset is a self-contained executable; no php
    /// or composer is required to launch the server.
    fn ensure_laravel_lsp(&self) -> Result<PathBuf> {
        let binary = laravel_lsp_binary().context("No data directory")?;
        let (suffix, sha256) = laravel_lsp_asset().context(
            "No managed laravel-lsp binary for this platform; install              laravel-lsp yourself (composer global require laravel/lsp)",
        )?;
        if binary.is_file() && file_sha256(&binary).ok().as_deref() == Some(sha256) {
            return Ok(binary);
        }
        ensure!(
            self.auto_install,
            "laravel-lsp is not installed and auto-install is disabled"
        );
        let dir = binary.parent().context("Invalid laravel-lsp directory")?;
        std::fs::create_dir_all(dir)?;
        let url = format!(
            "https://github.com/laravel/lsp/releases/download/             v{LARAVEL_LSP_VERSION}/server-v{LARAVEL_LSP_VERSION}-{suffix}"
        );
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(300))
            .user_agent("editor.izdrail.com")
            .build()?;
        let response = client.get(&url).send()?;
        ensure!(
            response.status().is_success(),
            "laravel-lsp download failed: HTTP {}",
            response.status()
        );
        let bytes = response.bytes()?;
        ensure!(
            bytes.len() < 128 * 1024 * 1024,
            "laravel-lsp download too large"
        );
        ensure!(
            sha256_hex(&bytes) == sha256,
            "laravel-lsp download failed its SHA-256 check"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix(".laravel-lsp-")
            .tempfile_in(dir)?;
        std::io::Write::write_all(&mut tmp, &bytes)?;
        tmp.persist(&binary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &binary,
                std::fs::Permissions::from_mode(0o755),
            )?;
        }
        Ok(binary)
    }
    fn install(&self, root: &std::path::Path, server: &Server) -> Result<()> {
        let parent = root.parent().context("Invalid managed server directory")?;
        std::fs::create_dir_all(parent)?;
        let lock_path = parent.join(format!(
            ".{}.lock",
            root.file_name()
                .context("Invalid install root")?
                .to_string_lossy()
        ));
        let lock_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .context("Server installation already in progress")?;
        struct Lock(PathBuf, Option<std::fs::File>);
        impl Drop for Lock {
            fn drop(&mut self) {
                drop(self.1.take());
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _lock = Lock(lock_path, Some(lock_file));
        let stage = tempfile::Builder::new()
            .prefix(".server-install-")
            .tempdir_in(parent)?;
        let staged = stage.path().join("new");
        std::fs::create_dir(&staged)?;
        for package in &server.packages {
            let (package_name, version) = package
                .rsplit_once('@')
                .context("Package version must be pinned")?;
            ensure!(
                !package_name.is_empty()
                    && version.split('.').count() >= 3
                    && version.bytes().all(|b| b.is_ascii_digit()
                        || matches!(b, b'.' | b'-' | b'a'..=b'z')),
                "Package version must be exact, not latest/range"
            );
            ensure!(
                !package.starts_with('-')
                    && package.contains('@')
                    && package.len() < 200
                    && package.bytes().all(|b| b.is_ascii_alphanumeric()
                        || matches!(b, b'@' | b'/' | b'-' | b'_' | b'.' | b'+')),
                "Managed packages must be pinned npm name@version entries"
            );
        }
        // Never run dependency lifecycle scripts or install into the user's project.
        let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let mut child = Command::new(npm)
            .args(["install", "--prefix"])
            .arg(&staged)
            .args([
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "--save-exact",
                "--engine-strict",
            ])
            .args(&server.packages)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Auto-install needs Node.js and npm on PATH")?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(180);
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(
                    status.success(),
                    "npm language server installation failed (check Node/npm version and connectivity)"
                );
                break;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("Language server install timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::fs::write(
            staged.join("editor-packages.json"),
            serde_json::to_vec(&server.packages)?,
        )?;
        let bin = staged.join("node_modules/.bin").join(if cfg!(windows) {
            format!("{}.cmd", server.command)
        } else {
            server.command.clone()
        });
        ensure!(
            bin.is_file(),
            "Package lacks configured language-server binary"
        );
        let backup = stage.path().join("old");
        let existed = root.exists();
        if existed {
            std::fs::rename(root, &backup)?;
        }
        if let Err(error) = std::fs::rename(&staged, root) {
            if existed {
                if let Err(rollback) = std::fs::rename(&backup, root) {
                    let recovery = stage.into_path();
                    anyhow::bail!(
                        "Server install failed: {error}; rollback failed: {rollback}; recovery at {}",
                        recovery.display()
                    );
                }
            }
            return Err(error.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tsz_is_off_by_default_and_opt_in_routes_only_typescript() {
        let mut registry = Registry::default();
        let tsz = &registry.servers["tsz"];
        assert!(!tsz.enabled);
        assert_eq!(tsz.command, "tsz-lsp");
        assert!(tsz.args.is_empty());
        assert!(tsz.packages.is_empty());

        for language in [
            "typescript",
            "typescriptreact",
            "javascript",
            "javascriptreact",
        ] {
            assert_eq!(registry.server(language, false).unwrap().0, "typescript");
        }
        registry.servers.get_mut("tsz").unwrap().enabled = true;
        for language in ["typescript", "typescriptreact"] {
            assert_eq!(registry.server(language, false).unwrap().0, "tsz");
        }
        for language in ["javascript", "javascriptreact"] {
            assert_eq!(registry.server(language, false).unwrap().0, "typescript");
        }
        assert_eq!(registry.server("php", false).unwrap().0, "phpantom");
        registry.servers.get_mut("tsz").unwrap().enabled = false;
        assert_eq!(
            registry.server("typescript", false).unwrap().0,
            "typescript"
        );
    }

    #[test]
    fn tsz_opt_in_does_not_change_existing_registry_choices() {
        let legacy = r#"
[servers.custom-typescript]
languages = ["typescript"]
command = "/my/typescript-server"
priority = 20
"#;
        let registry: Registry = toml::from_str(legacy).unwrap();
        assert!(!registry.servers.contains_key("tsz"));
        assert_eq!(
            registry.server("typescript", false).unwrap().0,
            "custom-typescript"
        );

        let opted_in: Registry = toml::from_str(&format!(
            "{legacy}\n[servers.tsz]\nlanguages = [\"typescript\", \"typescriptreact\"]\ncommand = \"/my/tsz-lsp\"\nenabled = true\npriority = 10\n"
        )).unwrap();
        assert_eq!(
            opted_in.server("typescript", false).unwrap().0,
            "custom-typescript"
        );
        let (name, server) = opted_in.server("typescriptreact", false).unwrap();
        assert_eq!(name, "tsz");
        assert_eq!(server.command, "/my/tsz-lsp");
        assert!(server.args.is_empty() && server.packages.is_empty());
    }

    #[test]
    fn php_server_presets_are_opt_in_and_do_not_install_intelephense() {
        let registry = Registry::default();
        let intel = &registry.servers["intelephense"];
        assert!(!intel.enabled);
        assert_eq!(intel.command, "intelephense");
        assert_eq!(intel.args, vec!["--stdio"]);
        assert!(intel.packages.is_empty());
        assert!(!registry.servers["php"].enabled);
        assert!(!registry.phpactor_opt_in);
    }
    #[test]
    fn phpactor_requires_explicit_opt_in_in_fresh_and_legacy_registries() {
        let fresh = Registry::default();
        assert!(!fresh.servers["php"].enabled);
        // phpactor stays opt-in: the fresh PHP provider is PHPantom, not it.
        assert_eq!(fresh.server("php", true).unwrap().0, "phpantom");
        assert_eq!(fresh.server("blade", false).unwrap().0, "phpantom");
        let legacy: Registry = toml::from_str(r#"
[servers.php]
languages = ["php", "blade"]
command = "phpactor"
args = ["language-server"]
enabled = true
"#).unwrap();
        assert!(legacy.server("php", true).is_none());
        let opted_in: Registry = toml::from_str(r#"
phpactor-opt-in = true
[servers.php]
languages = ["php", "blade"]
command = "phpactor"
args = ["language-server"]
enabled = true
"#).unwrap();
        assert_eq!(opted_in.server("php", true).unwrap().0, "php");
        assert_eq!(opted_in.server("blade", false).unwrap().0, "php");
    }

    #[test]
    fn missing_direct_server_is_detected_and_managed_is_not() {
        let registry = Registry::default();
        let mut server = registry.servers["php"].clone();
        server.command = "definitely-not-a-real-language-server-xyz".into();
        assert!(registry.is_missing(&server));
        server.packages = vec!["x@1.0.0".into()];
        assert!(!registry.is_missing(&server));
        let stock = registry.servers["php"].clone();
        assert!(is_phpactor_default(&stock));
        let mut own = stock.clone();
        own.command = "/opt/my-phpactor".into();
        assert!(!is_phpactor_default(&own));
        assert!(registry.is_missing(&own));
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut sh = registry.servers["php"].clone();
        sh.command = "sh".into();
        if cfg!(unix) {
            assert!(!registry.is_missing(&sh));
        }
    }
    #[test]
    fn phpantom_is_the_enabled_default_and_toggles_back_to_the_other_provider() {
        let mut registry = Registry::default();
        let phpantom = &registry.servers["phpantom"];
        assert!(phpantom.enabled);
        assert!(is_phpantom_default(phpantom));
        // 1.0.0 has no trust option, so none is sent.
        assert_eq!(phpantom.initialization_options, serde_json::json!({}));
        assert_eq!(registry.server("php", false).unwrap().0, "phpantom");
        // Another enabled PHP server never outranks the default provider.
        registry.servers.get_mut("intelephense").unwrap().enabled = true;
        assert_eq!(registry.server("php", false).unwrap().0, "phpantom");
        // Disabled: PHP is handed back to the next enabled provider.
        registry.servers.get_mut("phpantom").unwrap().enabled = false;
        assert_eq!(registry.server("php", false).unwrap().0, "intelephense");
        // Nothing enabled: no server, no silent fallback.
        registry.servers.get_mut("intelephense").unwrap().enabled = false;
        assert!(registry.server("php", false).is_none());
        // Other languages are untouched.
        assert_eq!(registry.server("python", false).unwrap().0, "python");
    }
    #[test]
    fn existing_registry_keeps_its_php_provider_when_phpantom_is_seeded() {
        let mut legacy: Registry = toml::from_str(
            r#"
phpactor-opt-in = true
[servers.php]
languages = ["php"]
command = "phpactor"
args = ["language-server"]
enabled = true
"#,
        )
        .unwrap();
        legacy.seed_phpantom();
        assert!(!legacy.servers["phpantom"].enabled);
        assert_eq!(legacy.server("php", false).unwrap().0, "php");
        let mut none: Registry = toml::from_str(
            r#"
[servers.php]
languages = ["php"]
command = "phpactor"
enabled = false
"#,
        )
        .unwrap();
        none.seed_phpantom();
        assert!(none.servers["phpantom"].enabled);
        // An entry the user already has is never overwritten.
        let mut kept = Registry::default();
        kept.servers.get_mut("phpantom").unwrap().enabled = false;
        kept.seed_phpantom();
        assert!(!kept.servers["phpantom"].enabled);
    }
    #[test]
    fn legacy_default_registry_seeds_phpantom_enabled() {
        // A registry written before PHPantom existed: only stock entries, all
        // disabled. The default must reach these users.
        let mut legacy: Registry = toml::from_str(
            r#"
[servers.php]
languages = ["php", "blade"]
command = "phpactor"
args = ["language-server"]
enabled = false
[servers.intelephense]
languages = ["php"]
command = "intelephense"
args = ["--stdio"]
enabled = false
[servers.laravel-lsp]
languages = ["php", "blade"]
command = "laravel-lsp"
enabled = false
"#,
        )
        .unwrap();
        legacy.seed_phpantom();
        assert!(legacy.servers["phpantom"].enabled);
        assert_eq!(legacy.server("php", true).unwrap().0, "phpantom");
    }
    #[test]
    fn enabled_laravel_lsp_in_a_legacy_registry_keeps_php_and_seeds_phpantom_off() {
        let mut legacy: Registry = toml::from_str(
            r#"
[servers.laravel-lsp]
languages = ["php", "blade"]
command = "laravel-lsp"
enabled = true
requires-laravel = true
"#,
        )
        .unwrap();
        legacy.seed_phpantom();
        assert!(!legacy.servers["phpantom"].enabled);
        assert_eq!(legacy.server("php", true).unwrap().0, "laravel-lsp");
    }
    #[test]
    fn write_enabled_keeps_comments_in_an_existing_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("language-servers.toml");
        std::fs::write(
            &path,
            "# my notes\n[servers.phpantom]\nlanguages = [\"php\"]\ncommand = \"phpantom_lsp\"\nenabled = true # keep\n",
        )
        .unwrap();
        let mut registry: Registry =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        registry.write_enabled(&path, "phpantom", false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my notes"));
        assert!(text.contains("enabled = false"));
    }
    #[test]
    fn phpantom_pins_cover_every_platform_and_overrides_are_not_managed() {
        if let Some(asset) = phpantom_asset() {
            assert_eq!(asset.archive.len(), 64);
            assert_eq!(asset.binary.len(), 64);
            assert!(asset.archive.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(asset.binary.chars().all(|c| c.is_ascii_hexdigit()));
            // Digests re-hashed against the served 1.0.0 release assets.
            let known = [
                ("x86_64-unknown-linux-gnu", "1fffb616066988a3f5fd17cf012c5f79ce5b6c2dfaee62960839607299fc2906", "c70c8331e761d5939b46d8d2566f1f3bbe53adc6c670dcb6e390abbae6e035eb"),
                ("aarch64-unknown-linux-gnu", "a95fb1cea746992f2b8570e1b7f4f6a5fdf0a294ebe7a9e891252c2a835ff326", "99e68915f13ddeeaec03c647d5f35190a27c8366d9c0dcad71b8e351df78d0d8"),
                ("x86_64-apple-darwin", "c2557cb0fce25984ed2bd0517eb6563f9ae62adc9b0f7f343f07293265516d1c", "22bbda0e1cb2c074ea4e8b24da7a2c583d250deb9c28c6ee41069080685e8442"),
                ("aarch64-apple-darwin", "9c4739327f822f4f3bde4706b722850da2217cb754292ac2dbbfd93ada282543", "f6b635e68adf2a96f4415d25759259dd87580eb55c8649dafc6c91415e060729"),
                ("x86_64-pc-windows-msvc", "372b84576c4cf6de2f27a5b2194fb4323e6202e51c105b5cd55a28327ed58e92", "32d364fcd7407b1407c0f6b60676f9ac41e563ddd3a58f174e3a688b242a8d8b"),
                ("aarch64-pc-windows-msvc", "5f8b11e534a496d0fb2b860baa8d54eff282fb7b81ceceef4fa08971cf609c88", "b5a8aadbf25a276da34e964b305aba7ab41229706a57d21b5d4b5356353ee502"),
            ];
            assert!(known.iter().any(|(target, archive, binary)| {
                *target == asset.target && *archive == asset.archive && *binary == asset.binary
            }));
        }
        let mut own = Registry::default().servers["phpantom"].clone();
        own.command = "/opt/phpantom/phpantom_lsp".into();
        assert!(!is_phpantom_default(&own));
        let mut with_args = Registry::default().servers["phpantom"].clone();
        with_args.args = vec!["--tcp".into()];
        assert!(!is_phpantom_default(&with_args));
        // Missing managed binary with auto-install off is reported, not run.
        let offline = Registry {
            auto_install: false,
            ..Registry::default()
        };
        let stock = offline.servers["phpantom"].clone();
        if phpantom_binary().is_some_and(|p| !p.is_file()) {
            assert!(offline.is_missing(&stock));
        }
    }
    #[test]
    fn phpantom_extraction_rejects_bad_archives_and_ignores_paths() {
        assert!(extract_phpantom(b"not an archive", false).is_err());
        assert!(extract_phpantom(b"not an archive", true).is_err());
        let mut tar_bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(
                &mut tar_bytes,
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(encoder);
            let body = b"#!/bin/sh\nexit 0\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "nested/dir/phpantom_lsp", &body[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        assert_eq!(
            extract_phpantom(&tar_bytes, false).unwrap(),
            b"#!/bin/sh\nexit 0\n".to_vec()
        );
        // An archive without the executable is an error, not an empty file.
        let mut other = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(
                &mut other,
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_cksum();
            builder.append_data(&mut header, "README", &b"x"[..]).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        assert!(extract_phpantom(&other, false).is_err());
    }
    #[test]
    fn enabled_flag_is_persisted_atomically_and_only_for_known_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("language-servers.toml");
        let mut registry = Registry::default();
        registry.write_enabled(&path, "phpantom", false).unwrap();
        let mut loaded: Registry =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!loaded.servers["phpantom"].enabled);
        assert!(loaded.servers["typescript"].enabled);
        assert!(loaded.server("php", false).is_none());
        loaded.write_enabled(&path, "phpantom", true).unwrap();
        let again: Registry =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(again.servers["phpantom"].enabled);
        assert_eq!(again.server("php", false).unwrap().0, "phpantom");
        assert!(registry.write_enabled(&path, "no-such-server", true).is_err());
        // Only the config file remains: no leftover temp files.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn stock_phpactor_entry_without_args_is_backfilled() {
        let mut registry: Registry = toml::from_str(
            r#"
[servers.php]
languages = ["php"]
command = "phpactor"

[servers.custom]
languages = ["php"]
command = "/opt/my-phpactor"
"#,
        )
        .unwrap();
        assert!(registry.servers["php"].args.is_empty());
        registry.normalize_stock_args();
        assert_eq!(registry.servers["php"].args, vec!["language-server"]);
        // Not the stock command: left alone.
        assert!(registry.servers["custom"].args.is_empty());
        // The seeded default never needs backfilling.
        let mut seeded = Registry::default();
        seeded.normalize_stock_args();
        assert_eq!(seeded.servers["php"].args, vec!["language-server"]);
    }

    #[test]
    fn auto_install_can_be_disabled_and_custom_commands_need_no_installer() {
        let registry = Registry {
            auto_install: false,
            ..Registry::default()
        };
        let command = Server {
            command: "python3".into(),
            args: vec!["--version".into()],
            ..Server::default()
        };
        assert_eq!(
            registry.command("custom", &command).unwrap().get_program(),
            "python3"
        );
        assert!(
            registry
                .command("../escape", &registry.servers["python"])
                .is_err()
        );
    }
    #[test]
    #[ignore = "explicit pinned npm install smoke in temporary directory"]
    fn actual_npm_auto_install() {
        let registry = Registry::default();
        let server = &registry.servers["python"];
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("pyright");
        registry.install(&destination, server).unwrap();
        assert!(
            destination
                .join("node_modules/.bin/pyright-langserver")
                .is_file()
        );
    }
    #[test]
    fn laravel_lsp_entry_is_seeded_disabled_and_gated() {
        let registry = Registry::default();
        let server = &registry.servers["laravel-lsp"];
        assert!(!server.enabled);
        assert!(server.requires_laravel);
        assert_eq!(server.languages, ["php", "blade"]);
        assert_eq!(server.command, "laravel-lsp");
        assert_eq!(server.initialization_options["phpEnvironment"], "auto");
        assert_eq!(
            server.initialization_options["pestGenerateDocBlocks"],
            false
        );
        assert!(is_laravel_lsp_default(server));
        // PHPantom is the default PHP server until laravel-lsp is opted in.
        assert_eq!(registry.server("php", true).unwrap().0, "phpantom");
        assert_eq!(registry.server("blade", false).unwrap().0, "phpantom");
        let mut own = server.clone();
        own.command = "/opt/laravel-lsp".into();
        assert!(!is_laravel_lsp_default(&own));
        assert!(registry.is_missing(&own));
    }
    #[test]
    fn enabled_laravel_lsp_wins_in_laravel_and_falls_back_elsewhere() {
        let mut registry = Registry::default();
        registry.servers.get_mut("laravel-lsp").unwrap().enabled = true;
        assert_eq!(registry.server("php", true).unwrap().0, "laravel-lsp");
        assert_eq!(registry.server("blade", true).unwrap().0, "laravel-lsp");
        // Outside Laravel the default PHPantom serves.
        assert_eq!(registry.server("php", false).unwrap().0, "phpantom");
        // With PHPantom switched off, phpactor is the explicit fallback.
        registry.servers.get_mut("phpantom").unwrap().enabled = false;
        registry.phpactor_opt_in = true;
        registry.servers.get_mut("php").unwrap().enabled = true;
        assert_eq!(registry.server("php", false).unwrap().0, "php");
        registry.servers.get_mut("php").unwrap().enabled = false;
        assert!(registry.server("php", false).is_none());
        assert_eq!(registry.server("php", true).unwrap().0, "laravel-lsp");
        // The managed default bundles its runtime: installable without php.
        let stock = registry.servers["laravel-lsp"].clone();
        assert!(!registry.is_missing(&stock));
    }
}

#[cfg(test)]
mod phpantom_install_tests {
    use super::{file_sha256, phpantom_needs_install_inner};

    #[test]
    fn missing_binary_needs_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phpantom_lsp");
        assert!(phpantom_needs_install_inner(
            true,
            Some(path),
            Some("deadbeef")
        ));
    }

    #[test]
    fn wrong_hash_needs_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phpantom_lsp");
        std::fs::write(&path, b"not the pinned binary").unwrap();
        assert!(phpantom_needs_install_inner(
            true,
            Some(path),
            Some("deadbeef")
        ));
    }

    #[test]
    fn matching_hash_needs_no_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phpantom_lsp");
        std::fs::write(&path, b"the pinned bytes").unwrap();
        let hash = file_sha256(&path).unwrap();
        assert!(!phpantom_needs_install_inner(
            true,
            Some(path),
            Some(&hash)
        ));
    }

    #[test]
    fn replaced_binary_is_rehashed() {
        // Cached good, then the file is replaced with the SAME length and
        // wrong content: the (path, mtime, len) cache key must miss and the
        // hash decides again. The launch path re-hashes unconditionally, so
        // even a same-mtime swap is caught before the binary ever runs.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phpantom_lsp");
        std::fs::write(&path, b"the pinned bytes!").unwrap();
        let hash = file_sha256(&path).unwrap();
        assert!(super::phpantom_binary_verified(&path, &hash));
        std::fs::write(&path, b"the swapped bytes").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(
                std::time::SystemTime::UNIX_EPOCH
                    + std::time::Duration::from_secs(1_700_000_000),
            )
            .unwrap();
        assert!(!super::phpantom_binary_verified(&path, &hash));
    }

    #[test]
    fn no_auto_install_asset_or_directory_needs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("phpantom_lsp");
        std::fs::write(&path, b"x").unwrap();
        assert!(!phpantom_needs_install_inner(
            false,
            Some(path.clone()),
            Some("deadbeef")
        ));
        assert!(!phpantom_needs_install_inner(true, Some(path), None));
        assert!(!phpantom_needs_install_inner(true, None, Some("deadbeef")));
    }
}
