//! Independent stdio LSP client. No Volt, WASI, PSP or debugger host.
use anyhow::{Context, Result, ensure};
use lapce_rpc::{
    RpcError,
    core::{CoreNotification, CoreRpcHandler},
    plugin::PluginId,
};
use lsp_types::{Position, Url};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub mod registry;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
type Pending =
    HashMap<u64, crossbeam_channel::Sender<std::result::Result<Value, RpcError>>>;
fn error(message: impl ToString) -> RpcError {
    RpcError {
        code: -32001,
        message: message.to_string(),
    }
}
fn read_message(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut length = None;
    let mut header_size = 0;
    loop {
        let mut line = String::new();
        let count = reader.take(8193).read_line(&mut line)?;
        if count == 0 {
            return Ok(None);
        }
        header_size += line.len();
        ensure!(header_size <= 8192, "Oversized LSP header");
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (key, value) = line.split_once(':').context("Malformed LSP header")?;
        if key.eq_ignore_ascii_case("content-length") {
            ensure!(length.is_none(), "Duplicate Content-Length");
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let length = length.context("Missing Content-Length")?;
    ensure!(length <= MAX_MESSAGE, "Oversized LSP message");
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}
fn write_message(writer: &mut impl Write, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_MESSAGE, "Oversized LSP message");
    write!(writer, "Content-Length: {}\r\n\r\n", bytes.len())?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

pub struct Client {
    pub id: PluginId,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Mutex<Child>,
    pending: Arc<Mutex<Pending>>,
    next: AtomicU64,
    pub capabilities: Value,
    /// The `serverInfo` object from the initialize response, kept so the UI
    /// can report which server name/version is actually running.
    pub server_info: Value,
    documents: Mutex<HashMap<PathBuf, String>>,
}
impl Client {
    pub fn start(
        mut command: Command,
        root: Option<&Path>,
        options: Value,
        core: CoreRpcHandler,
        name: &str,
    ) -> Result<Arc<Self>> {
        if let Some(root) = root {
            command.current_dir(root);
        }
        let program = command.get_program().to_string_lossy().into_owned();
        tracing::debug!(server = name, %program, "starting language server");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                tracing::error!(server = name, %program, %err, "cannot launch language server");
                err
            })
            .context("Cannot launch language server")?;
        tracing::debug!(server = name, pid = child.id(), "language server started");
        let stdin =
            Arc::new(Mutex::new(child.stdin.take().context("No server stdin")?));
        let stdout = child.stdout.take().context("No server stdout")?;
        let stderr = child.stderr.take().context("No server stderr")?;
        let pending: Arc<Mutex<Pending>> = Arc::new(Mutex::new(HashMap::new()));
        let responses = pending.clone();
        let writer = stdin.clone();
        let name = name.to_owned();
        let stderr_name = name.clone();
        let reader_core = core.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let result = (|| -> Result<()> {
                while let Some(message) = read_message(&mut reader)? {
                    if let Some(method) =
                        message.get("method").and_then(Value::as_str)
                    {
                        let params =
                            message.get("params").cloned().unwrap_or(Value::Null);
                        if let Some(id) = message.get("id") {
                            let result = match method {
                                "workspace/configuration" => Some(Value::Array(
                                    params["items"]
                                        .as_array()
                                        .map(|items| {
                                            items
                                                .iter()
                                                .map(|_| Value::Null)
                                                .collect()
                                        })
                                        .unwrap_or_default(),
                                )),
                                "workspace/workspaceFolders" => Some(Value::Null),
                                "window/workDoneProgress/create" => {
                                    Some(Value::Null)
                                }
                                _ => None,
                            };
                            let reply = match result {
                                Some(result) => {
                                    json!({"jsonrpc":"2.0", "id":id, "result":result})
                                }
                                None => {
                                    json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601,"message":"Client method not supported"}})
                                }
                            };
                            write_message(&mut *writer.lock(), &reply)?;
                        } else if method == "textDocument/publishDiagnostics" {
                            if let Ok(diagnostics) = serde_json::from_value(params) {
                                reader_core.notification(
                                    CoreNotification::PublishDiagnostics {
                                        diagnostics,
                                        source: Some(name.clone()),
                                    },
                                );
                            }
                        } else if method == "window/showMessage" {
                            if let Ok(message) = serde_json::from_value(params) {
                                reader_core.notification(
                                    CoreNotification::ShowMessage {
                                        title: name.clone(),
                                        message,
                                    },
                                );
                            }
                        }
                    } else if let Some(id) =
                        message.get("id").and_then(Value::as_u64)
                    {
                        if let Some(sender) = responses.lock().remove(&id) {
                            let result = if let Some(err) = message.get("error") {
                                Err(RpcError {
                                    code: err["code"].as_i64().unwrap_or(-32001),
                                    message: err["message"]
                                        .as_str()
                                        .unwrap_or("Language server error")
                                        .into(),
                                })
                            } else {
                                Ok(message
                                    .get("result")
                                    .cloned()
                                    .unwrap_or(Value::Null))
                            };
                            let _ = sender.send(result);
                        }
                    }
                }
                Ok(())
            })();
            let why = result
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "Language server exited".into());
            for (_, sender) in responses.lock().drain() {
                let _ = sender.send(Err(error(&why)));
            }
            tracing::warn!(server = %name, %why, "LSP transport closed (server crashed or exited)");
        });
        std::thread::spawn(move || {
            if lapce_core::diagnostics::is_debug() {
                // Debug mode: keep server stderr in the log, one capped line at a time.
                for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                    let line: String = line.chars().take(2000).collect();
                    tracing::debug!(server = %stderr_name, "stderr: {line}");
                }
                tracing::debug!(server = %stderr_name, "stderr closed");
                return;
            }
            // Drain stderr without retaining unbounded log text.
            let mut stderr = stderr;
            let mut chunk = [0; 4096];
            while stderr.read(&mut chunk).is_ok_and(|count| count > 0) {}
        });
        let mut client = Self {
            id: PluginId::next(),
            stdin,
            child: Mutex::new(child),
            pending,
            next: AtomicU64::new(1),
            capabilities: Value::Null,
            server_info: Value::Null,
            documents: Mutex::new(HashMap::new()),
        };
        let root_uri = root.and_then(|path| Url::from_directory_path(path).ok());
        let result = client.request("initialize", json!({
            "processId": std::process::id(), "rootUri": root_uri,
            "clientInfo": {"name":"editor.izdrail.com", "version":env!("CARGO_PKG_VERSION")},
            "capabilities": {"general":{"positionEncodings":["utf-16"]}, "textDocument": {
                "synchronization":{"didSave":true},
                "completion":{"completionItem":{"snippetSupport":true,"resolveSupport":{"properties":["documentation","detail","additionalTextEdits"]}}},
                "hover":{"contentFormat":["markdown","plaintext"]},
                "publishDiagnostics":{"versionSupport":true}
            }}, "initializationOptions":options,
            "workspaceFolders": root_uri.as_ref().map(|uri| vec![json!({"uri":uri,"name":root.unwrap().file_name().unwrap_or_default().to_string_lossy()})])
        })).map_err(|e| anyhow::anyhow!(e.message))?;
        client.capabilities = result["capabilities"].clone();
        client.server_info = result["serverInfo"].clone();
        ensure!(
            client
                .capabilities
                .get("positionEncoding")
                .and_then(Value::as_str)
                .unwrap_or("utf-16")
                == "utf-16",
            "Unsupported server position encoding"
        );
        client.notify("initialized", json!({}))?;
        Ok(Arc::new(client))
    }
    pub fn request(
        &self,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, RpcError> {
        self.request_timeout(method, params, Duration::from_secs(20))
    }
    fn request_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> std::result::Result<Value, RpcError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.pending.lock().insert(id, tx);
        if let Err(err) = write_message(
            &mut *self.stdin.lock(),
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        ) {
            self.pending.lock().remove(&id);
            return Err(error(err));
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().remove(&id);
                let _ = self.notify("$/cancelRequest", json!({"id":id}));
                Err(error("Language server request timed out"))
            }
        }
    }
    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        write_message(
            &mut *self.stdin.lock(),
            &json!({"jsonrpc":"2.0","method":method,"params":params}),
        )
    }
    pub fn alive(&self) -> bool {
        self.child
            .lock()
            .try_wait()
            .is_ok_and(|status| status.is_none())
    }
    pub fn sync(
        &self,
        path: &Path,
        language: &str,
        text: &str,
        version: u64,
    ) -> Result<()> {
        ensure!(
            text.len() < MAX_MESSAGE / 2,
            "Document exceeds LSP sync size limit"
        );
        let uri = Url::from_file_path(path)
            .map_err(|_| anyhow::anyhow!("Invalid file URI"))?;
        let version = i32::try_from(version).context("Document version overflow")?;
        let mut documents = self.documents.lock();
        match documents.get(path) {
            None => self.notify("textDocument/didOpen", json!({"textDocument":{"uri":uri,"languageId":language,"version":version,"text":text}}))?,
            Some(old) if old != text => {
                let sync = &self.capabilities["textDocumentSync"];
                let kind = sync.as_u64().or_else(|| sync["change"].as_u64()).unwrap_or(0);
                if kind == 0 { return Ok(()); }
                let change = if kind == 2 {
                    let end = utf16_end(old);
                    json!({"range":{"start":{"line":0,"character":0},"end":end},"text":text})
                } else { json!({"text":text}) };
                self.notify("textDocument/didChange", json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[change]}))?;
            }
            _ => {}
        }
        documents.insert(path.to_path_buf(), text.to_owned());
        Ok(())
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        let sync = &self.capabilities["textDocumentSync"];
        if sync["save"].is_null() || sync["save"] == false {
            return Ok(());
        }
        let mut params = json!({"textDocument":{"uri":Url::from_file_path(path).map_err(|_| anyhow::anyhow!("Invalid URI"))?}});
        if sync["save"]["includeText"] == true {
            params["text"] = json!(self.documents.lock().get(path));
        }
        self.notify("textDocument/didSave", params)
    }
    pub fn close(&self, path: &Path) {
        if self.documents.lock().remove(path).is_some() {
            if let Ok(uri) = Url::from_file_path(path) {
                let _ = self.notify(
                    "textDocument/didClose",
                    json!({"textDocument":{"uri":uri}}),
                );
            }
        }
    }
    pub fn shutdown(&self) {
        let _ = self.request_timeout(
            "shutdown",
            Value::Null,
            Duration::from_millis(500),
        );
        let _ = self.notify("exit", Value::Null);
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut child = self.child.lock();
        while Instant::now() < deadline
            && child.try_wait().is_ok_and(|status| status.is_none())
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let child = self.child.get_mut();
        let _ = child.kill();
        let _ = child.wait();
    }
}
fn utf16_end(text: &str) -> Position {
    let mut line = 0;
    let mut character = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            line += 1;
            character = 0;
        } else if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16() as u32;
        }
    }
    Position { line, character }
}

/// Laravel project evidence for registry gating: artisan at the nearest
/// project root or a composer.json requiring laravel/framework, the same
/// static detection the LexLaravel lexer routing uses. The detected root is
/// returned so a Laravel-only server launches in the application directory
/// even when the workspace opened a subdirectory or a parent of it.
fn detect_laravel(root: Option<&Path>) -> (bool, Option<PathBuf>) {
    let Some(root) = root else {
        return (false, None);
    };
    let profile = lapce_core::project_profile::detect(&root.join("artisan"));
    let laravel_root = if profile.laravel {
        profile.root.clone()
    } else {
        None
    };
    (profile.laravel, laravel_root)
}

/// Servers that must not run without a user-opened folder (item 385).
/// phpactor resolves its project root from the process cwd when no root is
/// passed, then indexes or dies there. Servers that legitimately support
/// single files (rust-analyzer, gopls, the npm-managed servers, ...) are
/// deliberately not listed.
fn workspace_dependent(server: &registry::Server) -> bool {
    (server.command == "phpactor" || server.command == registry::PHPANTOM_COMMAND)
        && server.packages.is_empty()
}

pub enum Job {
    Sync(crate::buffer::Buffer),
    Save(PathBuf),
    Close(PathBuf),
    Request {
        buffer: crate::buffer::Buffer,
        method: String,
        params: Value,
        callback:
            Box<dyn FnOnce(std::result::Result<(PluginId, Value), RpcError>) + Send>,
    },
    Resolve {
        id: PluginId,
        method: String,
        item: Value,
        callback: Box<dyn FnOnce(std::result::Result<Value, RpcError>) + Send>,
    },
    /// Settings-UI control of one registry server: `status`, `enable`,
    /// `disable` or `restart`. Enable/disable persist to the global
    /// language-servers.toml, stop servers that are no longer the selected
    /// provider (clearing their diagnostics) and re-sync open documents so the
    /// next provider starts. Answers with the resulting provider status.
    Control {
        action: String,
        name: String,
        callback: Box<
            dyn FnOnce(
                    std::result::Result<
                        lapce_rpc::proxy::LspProviderStatus,
                        String,
                    >,
                ) + Send,
        >,
    },
    /// A managed PHPantom install (download + verify + write) finished off
    /// the manager thread.
    PhpantomInstalled {
        name: String,
        result: std::result::Result<(), String>,
    },
    Shutdown,
}
/// Guarantees a PhpantomInstalled reply even when the install thread
/// panics: drop sends the Err unless the thread disarmed the guard by
/// sending its result first.
struct InstallReply {
    reply: Option<crossbeam_channel::Sender<Job>>,
    name: String,
}
impl Drop for InstallReply {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(Job::PhpantomInstalled {
                name: self.name.clone(),
                result: Err(
                    "install thread ended without reporting (panic)".to_string(),
                ),
            });
        }
    }
}
/// Where `enable`/`disable` persist to and reload from. `None` (tests built
/// with `with_registry`) keeps the change in memory only.
#[derive(Clone, Copy)]
struct Store {
    load: fn() -> Result<registry::Registry>,
    save: fn(&str, bool) -> Result<()>,
}
pub struct Manager {
    sender: crossbeam_channel::Sender<Job>,
}
impl Manager {
    pub fn new(root: Option<PathBuf>, core: CoreRpcHandler) -> Self {
        Self::spawn(
            root,
            core,
            registry::Registry::load(),
            Some(Store {
                load: registry::Registry::load,
                save: registry::set_server_enabled,
            }),
        )
    }
    pub(crate) fn with_registry(
        root: Option<PathBuf>,
        core: CoreRpcHandler,
        registry: Result<registry::Registry>,
    ) -> Self {
        Self::spawn(root, core, registry, None)
    }
    fn spawn(
        root: Option<PathBuf>,
        core: CoreRpcHandler,
        registry: Result<registry::Registry>,
        store: Option<Store>,
    ) -> Self {
        let (sender, receiver) = crossbeam_channel::unbounded();
        let resync = sender.clone();
        std::thread::spawn(move || {
            let mut registry = registry;
            let mut last_errors: HashMap<String, String> = HashMap::new();
            let mut clients: HashMap<String, Arc<Client>> = HashMap::new();
            let mut failed: HashMap<String, (Instant, u32)> = HashMap::new();
            let mut missing: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut no_workspace_notified: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut installing: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut laravel_probe: Option<(Instant, bool, Option<PathBuf>)> = None;
            let mut documents: HashMap<PathBuf, crate::buffer::Buffer> =
                HashMap::new();
            while let Ok(job) = receiver.recv() {
                let (buffer, request) = match job {
                    Job::Resolve {
                        id,
                        method,
                        item,
                        callback,
                    } => {
                        let client = clients.values().find(|client| client.id == id);
                        callback(
                            client
                                .map(|client| client.request(&method, item))
                                .unwrap_or_else(|| {
                                    Err(error("Language server no longer available"))
                                }),
                        );
                        continue;
                    }
                    Job::Control {
                        action,
                        name,
                        callback,
                    } => {
                        let laravel =
                            laravel_probe.as_ref().is_some_and(|probe| probe.1);
                        let changed = action != "status";
                        let outcome: std::result::Result<(), String> =
                            match action.as_str() {
                                "status" | "restart" => Ok(()),
                                "enable" | "disable" => {
                                    let enabled = action == "enable";
                                    let next = match &store {
                                        Some(store) => (store.save)(&name, enabled)
                                            .and_then(|()| (store.load)())
                                            .map_err(|e| e.to_string()),
                                        None => match registry.as_ref() {
                                            Ok(current)
                                                if current
                                                    .servers
                                                    .contains_key(&name) =>
                                            {
                                                let mut next = current.clone();
                                                if let Some(server) =
                                                    next.servers.get_mut(&name)
                                                {
                                                    server.enabled = enabled;
                                                }
                                                Ok(next)
                                            }
                                            Ok(_) => Err(format!(
                                                "Unknown language server {name}"
                                            )),
                                            Err(error) => Err(error.to_string()),
                                        },
                                    };
                                    next.map(|next| {
                                        registry = Ok(next);
                                    })
                                }
                                other => Err(format!(
                                    "Unknown language server action {other}"
                                )),
                            };
                        if outcome.is_ok() && changed {
                            failed.remove(&name);
                            missing.remove(&name);
                            no_workspace_notified.remove(&name);
                            last_errors.remove(&name);
                            if let Ok(current) = registry.as_ref() {
                                // Stop every client that is no longer the
                                // selected provider for its languages (and the
                                // one being restarted).
                                let mut doomed = Vec::new();
                                for client_name in clients.keys() {
                                    let wanted = current
                                        .servers
                                        .get(client_name)
                                        .is_some_and(|server| {
                                            server.languages.iter().any(|language| {
                                                current
                                                    .server(language, laravel)
                                                    .is_some_and(|(selected, _)| {
                                                        &selected == client_name
                                                    })
                                            })
                                        });
                                    if !wanted
                                        || (action == "restart"
                                            && *client_name == name)
                                    {
                                        doomed.push(client_name.clone());
                                    }
                                }
                                let mut languages: Vec<String> = current
                                    .servers
                                    .get(&name)
                                    .map(|server| server.languages.clone())
                                    .unwrap_or_default();
                                for stopped in doomed {
                                    if let Some(client) = clients.remove(&stopped) {
                                        if let Some(server) =
                                            current.servers.get(&stopped)
                                        {
                                            languages
                                                .extend(server.languages.clone());
                                            for open in
                                                documents.values().filter(|open| {
                                                    server.languages.iter().any(
                                                        |language| {
                                                            language
                                                                == open.language_id
                                                        },
                                                    )
                                                })
                                            {
                                                if let Ok(uri) =
                                                    Url::from_file_path(&open.path)
                                                {
                                                    core.notification(
                                                        CoreNotification::PublishDiagnostics {
                                                            diagnostics: lsp_types::PublishDiagnosticsParams::new(
                                                                uri,
                                                                vec![],
                                                                None,
                                                            ),
                                                            source: Some(stopped.clone()),
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                        client.shutdown();
                                    }
                                    failed.remove(&stopped);
                                    missing.remove(&stopped);
                                    last_errors.remove(&stopped);
                                }
                                // Re-open the affected documents so the
                                // now-selected provider starts and serves them.
                                for open in documents.values().filter(|open| {
                                    languages
                                        .iter()
                                        .any(|language| language == open.language_id)
                                }) {
                                    let _ = resync.send(Job::Sync(open.clone()));
                                }
                            }
                        }
                        callback(outcome.map(|()| {
                            provider_status(
                                &registry,
                                &name,
                                laravel,
                                &clients,
                                &failed,
                                &missing,
                                &last_errors,
                            )
                        }));
                        continue;
                    }
                    Job::PhpantomInstalled { name, result } => {
                        installing.remove(&name);
                        match result {
                            Ok(()) => {
                                failed.remove(&name);
                                // Retry the start for every open document
                                // this server serves.
                                let languages = registry
                                    .as_ref()
                                    .ok()
                                    .and_then(|registry| {
                                        registry.servers.get(&name).map(
                                            |server| server.languages.clone(),
                                        )
                                    })
                                    .unwrap_or_default();
                                for open in documents.values().filter(|open| {
                                    languages
                                        .iter()
                                        .any(|language| language == &open.language_id)
                                }) {
                                    let _ = resync.send(Job::Sync(open.clone()));
                                }
                            }
                            Err(error) => {
                                let failures = failed
                                    .get(&name)
                                    .map(|(_, count)| *count)
                                    .unwrap_or(0)
                                    + 1;
                                failed.insert(
                                    name.clone(),
                                    (Instant::now(), failures),
                                );
                                last_errors.insert(name.clone(), error.clone());
                                core.notification(CoreNotification::ShowMessage {
                                    title: "Language server".into(),
                                    message: lsp_types::ShowMessageParams {
                                        typ: lsp_types::MessageType::ERROR,
                                        message: start_failure_message(
                                            &name,
                                            &anyhow::anyhow!(error),
                                            failures,
                                        ),
                                    },
                                });
                            }
                        }
                        continue;
                    }
                    Job::Shutdown => {
                        for (_, client) in clients.drain() {
                            client.shutdown();
                        }
                        break;
                    }
                    Job::Close(path) => {
                        documents.remove(&path);
                        for client in clients.values() {
                            client.close(&path);
                        }
                        continue;
                    }
                    Job::Save(path) => {
                        for client in clients.values() {
                            let _ = client.save(&path);
                        }
                        continue;
                    }
                    Job::Sync(buffer) => (buffer, None),
                    Job::Request {
                        buffer,
                        method,
                        params,
                        callback,
                    } => (buffer, Some((method, params, callback))),
                };
                documents.insert(buffer.path.clone(), buffer.clone());
                let result = (|| -> Result<Arc<Client>> {
                    let registry = registry
                        .as_ref()
                        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                    // Probe for a Laravel project only when a seeded server
                    // needs the answer, and reuse it for 60 seconds.
                    if registry
                        .servers
                        .values()
                        .any(|server| server.enabled && server.requires_laravel)
                        && laravel_probe.as_ref().is_none_or(|(at, ..)| {
                            at.elapsed() >= Duration::from_secs(60)
                        })
                    {
                        let (laravel, detected_root) =
                            detect_laravel(root.as_deref());
                        laravel_probe =
                            Some((Instant::now(), laravel, detected_root));
                    }
                    let (laravel_project, laravel_root) = laravel_probe
                        .as_ref()
                        .map(|(_, laravel, detected)| (*laravel, detected.clone()))
                        .unwrap_or_default();
                    let (name, server) = registry
                        .server(buffer.language_id, laravel_project)
                        .context("No enabled language server for this file")?;
                    // phpactor without a workspace resolves the proxy's cwd
                    // as its project root, then indexes or dies there (item
                    // 385). Never spawn it outside a user-opened folder: no
                    // cwd or parent-directory fallback, so nothing outside
                    // the opened folder is ever indexed. Other servers keep
                    // their single-file behavior.
                    if root.is_none() && workspace_dependent(&server) {
                        if no_workspace_notified.insert(name.clone()) {
                            core.notification(CoreNotification::ShowMessage {
                                title: "Language server".into(),
                                message: lsp_types::ShowMessageParams {
                                    typ: lsp_types::MessageType::INFO,
                                    message: format!(
                                        "{name}: open a folder to enable PHP language features; the PHP language server uses the opened folder as its project root and is not started for single files"
                                    ),
                                },
                            });
                        }
                        anyhow::bail!(
                            "{name} requires an open folder (no workspace root)"
                        );
                    }
                    if clients.get(&name).is_some_and(|client| !client.alive()) {
                        clients.remove(&name);
                    }
                    if !clients.contains_key(&name) {
                        if let Some((at, failures)) = failed.get(&name) {
                            if *failures >= MAX_START_FAILURES {
                                // Gave up after the final toast: stay quiet
                                // like a missing server for the rest of the
                                // session instead of re-toasting every 30s.
                                anyhow::bail!(
                                    "{name} language server disabled for this session after {failures} failed starts"
                                );
                            }
                            ensure!(
                                at.elapsed() >= Duration::from_secs(30),
                                "Language server recently failed; retry in 30 seconds"
                            );
                        }
                        if registry.is_missing(&server) {
                            // Not installed and not auto-installable: stay quiet
                            // instead of popping an error on every startup.
                            last_errors.insert(
                                name.clone(),
                                format!(
                                    "{name} language server is not installed ({} not found)",
                                    server.command
                                ),
                            );
                            if missing.insert(name.clone()) {
                                tracing::info!(
                                    server = %name,
                                    command = %server.command,
                                    "language server not found on PATH; disabled for this session"
                                );
                            }
                            anyhow::bail!(
                                "{name} language server is not installed ({} not found on PATH)",
                                server.command
                            );
                        }
                        if registry::is_phpantom_default(&server)
                            && registry.phpantom_needs_install()
                        {
                            // Install off this thread: a slow download must
                            // not block every other language server.
                            if installing.insert(name.clone()) {
                                core.notification(CoreNotification::ShowMessage {
                                    title: "Language server".into(),
                                    message: lsp_types::ShowMessageParams {
                                        typ: lsp_types::MessageType::INFO,
                                        message: format!(
                                            "Installing {name}: one-time download, verified against a pinned SHA-256 before it runs"
                                        ),
                                    },
                                });
                                let reply = resync.clone();
                                let install_name = name.clone();
                                std::thread::spawn(move || {
                                    // A panic must still answer, or the
                                    // manager keeps the name in `installing`
                                    // forever and PHPantom never starts in
                                    // this proxy.
                                    let mut guard = InstallReply {
                                        reply: Some(reply),
                                        name: install_name,
                                    };
                                    let result =
                                        registry::Registry::install_phpantom()
                                            .map(|_| ())
                                            .map_err(|error| error.to_string());
                                    if let Some(reply) = guard.reply.take() {
                                        let _ = reply.send(
                                            Job::PhpantomInstalled {
                                                name: guard.name.clone(),
                                                result,
                                            },
                                        );
                                    }
                                });
                            }
                            // Not a failure: this bail leaves the start
                            // closure as its Err, which only answers the
                            // optional Request callback (Sync jobs carry
                            // none). The failure counter and the error toast
                            // live in the `match launch` Err arm below, which
                            // this path never reaches, so the re-sync sent
                            // when the install completes is not throttled.
                            anyhow::bail!("{name} is being installed");
                        }
                        core.notification(CoreNotification::ShowMessage {
                            title: "Language server".into(),
                            message: lsp_types::ShowMessageParams {
                                typ: lsp_types::MessageType::INFO,
                                message: format!("Preparing {name} language server"),
                            },
                        });
                        let server_root = if server.requires_laravel {
                            laravel_root.as_deref().or(root.as_deref())
                        } else {
                            root.as_deref()
                        };
                        let launch =
                            registry.command(&name, &server).and_then(|command| {
                                Client::start(
                                    command,
                                    server_root,
                                    server.initialization_options,
                                    core.clone(),
                                    &name,
                                )
                            });
                        let client = match launch {
                            Ok(client) => client,
                            Err(error) => {
                                let failures = failed
                                    .get(&name)
                                    .map(|(_, count)| *count)
                                    .unwrap_or(0)
                                    + 1;
                                failed
                                    .insert(name.clone(), (Instant::now(), failures));
                                last_errors.insert(name.clone(), error.to_string());
                                core.notification(CoreNotification::ShowMessage {
                                    title: "Language server".into(),
                                    message: lsp_types::ShowMessageParams {
                                        typ: lsp_types::MessageType::ERROR,
                                        message: start_failure_message(
                                            &name, &error, failures,
                                        ),
                                    },
                                });
                                return Err(error);
                            }
                        };
                        failed.remove(&name);
                        last_errors.remove(&name);
                        {
                            let info = &client.server_info;
                            core.notification(CoreNotification::ShowMessage {
                                title: "Language server".into(),
                                message: lsp_types::ShowMessageParams {
                                    typ: lsp_types::MessageType::INFO,
                                    message: ready_message(
                                        &name,
                                        info.get("name").and_then(Value::as_str),
                                        info.get("version").and_then(Value::as_str),
                                    ),
                                },
                            });
                        }
                        // Reopen retained documents routed to this provider, not
                        // every language it lists. For example, the stock
                        // server may start for JS while TSZ owns TypeScript.
                        let owned_languages: Vec<_> = server
                            .languages
                            .iter()
                            .filter(|language| {
                                registry
                                    .server(language, laravel_project)
                                    .is_some_and(|(selected, _)| selected == name)
                            })
                            .map(String::as_str)
                            .collect();
                        for open in documents.values().filter(|open| {
                            owned_languages.contains(&open.language_id)
                        }) {
                            client.sync(
                                &open.path,
                                open.language_id,
                                &open.rope.to_string(),
                                open.rev,
                            )?;
                        }
                        clients.insert(name.clone(), client);
                    }
                    let client = clients[&name].clone();
                    client.sync(
                        &buffer.path,
                        buffer.language_id,
                        &buffer.rope.to_string(),
                        buffer.rev,
                    )?;
                    Ok(client)
                })();
                if let Some((method, params, callback)) = request {
                    callback(match result {
                        Ok(client) => client
                            .request(&method, params)
                            .map(|value| (client.id, value)),
                        Err(err) => Err(error(err)),
                    });
                }
            }
            for (_, client) in clients {
                client.shutdown();
            }
        });
        Self { sender }
    }
    pub fn send(&self, job: Job) {
        let _ = self.sender.send(job);
    }
}

/// Features a running server offers that the editor client also wires today
/// (completion, hover, definition, pushed diagnostics). Never lists what the
/// client cannot use, so the settings page does not over-promise.
fn provider_features(_name: &str, capabilities: &Value) -> Vec<String> {
    let has = |key: &str| {
        capabilities
            .get(key)
            .is_some_and(|value| !value.is_null() && *value != Value::Bool(false))
    };
    let mut features = Vec::new();
    if has("completionProvider") {
        features.push("Code completion".to_string());
    }
    if has("definitionProvider") {
        features.push("Go to definition".to_string());
    }
    if has("hoverProvider") {
        features.push("Hover documentation".to_string());
    }
    if has("diagnosticProvider") {
        features.push("Diagnostics".to_string());
    }
    features
}
/// Snapshot of one registry server for the settings UI.
fn provider_status(
    registry: &Result<registry::Registry>,
    name: &str,
    laravel: bool,
    clients: &HashMap<String, Arc<Client>>,
    failed: &HashMap<String, (Instant, u32)>,
    missing: &std::collections::HashSet<String>,
    last_errors: &HashMap<String, String>,
) -> lapce_rpc::proxy::LspProviderStatus {
    let mut status = lapce_rpc::proxy::LspProviderStatus {
        name: name.to_string(),
        ..Default::default()
    };
    let registry = match registry {
        Ok(registry) => registry,
        Err(error) => {
            status.state = "failed".into();
            status.last_error = Some(error.to_string());
            return status;
        }
    };
    status.active_provider =
        registry.server("php", laravel).map(|(selected, _)| selected);
    let Some(server) = registry.servers.get(name) else {
        status.state = "missing".into();
        status.last_error = Some(format!("Unknown language server {name}"));
        return status;
    };
    status.enabled = server.enabled && registry.enabled;
    status.last_error = last_errors.get(name).cloned();
    if !status.enabled {
        status.state = "disabled".into();
        return status;
    }
    if let Some(client) = clients.get(name).filter(|client| client.alive()) {
        status.state = "running".into();
        status.last_error = None;
        status.server_name = client
            .server_info
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned);
        status.version = client
            .server_info
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned);
        status.features = provider_features(name, &client.capabilities);
    } else if failed.contains_key(name) {
        status.state = "failed".into();
    } else if missing.contains(name) {
        status.state = "missing".into();
    } else {
        status.state = "stopped".into();
    }
    status
}

/// Consecutive language-server start failures after which the proxy gives
/// up for the session: later requests bail quietly instead of surfacing the
/// same spawn error every 30 seconds.
pub const MAX_START_FAILURES: u32 = 3;

/// User-facing message for a failed language-server start: the bare error
/// while retries remain, then a final note that the server is disabled for
/// this session once MAX_START_FAILURES is reached.
pub fn start_failure_message(
    server_id: &str,
    error: &anyhow::Error,
    failures: u32,
) -> String {
    if failures >= MAX_START_FAILURES {
        format!(
            "{server_id}: {error} (disabled for this session after {failures} failed starts)"
        )
    } else {
        format!("{server_id}: {error}")
    }
}

/// User-facing one-liner reporting which language-server name and version
/// actually started (rank-12 source/version reporting). Falls back to the
/// registry id when the server does not send `serverInfo`.
pub fn ready_message(
    server_id: &str,
    name: Option<&str>,
    version: Option<&str>,
) -> String {
    match (name, version) {
        (Some(name), Some(version)) => {
            format!("{server_id}: {name} {version} ready")
        }
        (Some(name), None) => format!("{server_id}: {name} ready"),
        _ => format!("{server_id} language server ready"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framing_unicode_and_limits() {
        let value = json!({"text":"λ🙂\r\n"});
        let mut bytes = Vec::new();
        write_message(&mut bytes, &value).unwrap();
        assert_eq!(
            read_message(&mut std::io::Cursor::new(bytes)).unwrap(),
            Some(value)
        );
        for header in [
            "Content-Length: 16777217\r\n\r\n",
            "X: x\r\n\r\n",
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n",
        ] {
            assert!(read_message(&mut std::io::Cursor::new(header)).is_err());
        }
        assert_eq!(
            utf16_end("λ🙂"),
            Position {
                line: 0,
                character: 3
            }
        );
        assert_eq!(
            utf16_end("a\r\nb\rc\n🙂"),
            Position {
                line: 3,
                character: 2
            }
        );
    }
    #[test]
    fn start_failure_message_disables_after_repeated_failures() {
        let error = anyhow::anyhow!("spawn failed");
        assert_eq!(
            start_failure_message("php", &error, 1),
            "php: spawn failed"
        );
        assert_eq!(
            start_failure_message("php", &error, MAX_START_FAILURES - 1),
            "php: spawn failed"
        );
        assert_eq!(
            start_failure_message("php", &error, MAX_START_FAILURES),
            "php: spawn failed (disabled for this session after 3 failed starts)"
        );
        assert!(MAX_START_FAILURES >= 2);
    }

    #[test]
    fn ready_message_reports_server_version() {
        assert_eq!(
            ready_message("php", Some("phpactor"), Some("2026.10.07.0")),
            "php: phpactor 2026.10.07.0 ready"
        );
        assert_eq!(
            ready_message("php", Some("phpactor"), None),
            "php: phpactor ready"
        );
        assert_eq!(
            ready_message("php", None, Some("1.0")),
            "php language server ready"
        );
        assert_eq!(ready_message("php", None, None), "php language server ready");
    }

    #[test]
    fn registry_serializes_and_selects_language_without_wasm() {
        let registry = registry::Registry::default();
        let text = toml::to_string_pretty(&registry).unwrap();
        let loaded: registry::Registry = toml::from_str(&text).unwrap();
        assert_eq!(loaded.server("python", false).unwrap().0, "python");
        assert!(loaded.server("unknown", false).is_none());
        assert!(loaded.servers["laravel-lsp"].requires_laravel);
        assert!(!loaded.servers["php"].requires_laravel);
    }
    #[test]
    fn detect_laravel_roots() {
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(detect_laravel(Some(plain.path())), (false, None));
        assert_eq!(detect_laravel(None), (false, None));
        let app = tempfile::tempdir().unwrap();
        std::fs::write(app.path().join("artisan"), "<?php").unwrap();
        assert_eq!(
            detect_laravel(Some(app.path())),
            (true, Some(app.path().to_path_buf()))
        );
        // Composer-only detection matches the LexLaravel lexer routing.
        let composer = tempfile::tempdir().unwrap();
        std::fs::write(
            composer.path().join("composer.json"),
            r#"{"require":{"laravel/framework":"^12"}}"#,
        )
        .unwrap();
        assert_eq!(detect_laravel(Some(composer.path())).0, true);
        // A subdirectory of a Laravel app resolves the application root.
        let nested = app.path().join("app/Models");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            detect_laravel(Some(&nested)),
            (true, Some(app.path().to_path_buf()))
        );
    }
    #[test]
    fn laravel_gated_server_skips_plain_projects_and_serves_laravel() {
        use lapce_rpc::buffer::BufferId;
        let registry = || registry::Registry {
            enabled: true,
            auto_install: false,
            phpactor_opt_in: true,
            servers: HashMap::from([(
                "mock-laravel".into(),
                registry::Server {
                    languages: vec!["python".into()],
                    command: "python3".into(),
                    args: vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/src/lsp/mock_server.py"
                        )
                        .into(),
                    ],
                    requires_laravel: true,
                    ..registry::Server::default()
                },
            )]),
        };
        let request = |root: &std::path::Path| {
            let manager = Manager::with_registry(
                Some(root.to_path_buf()),
                CoreRpcHandler::new(),
                Ok(registry()),
            );
            let path = root.join("file.py");
            std::fs::write(&path, "orig").unwrap();
            let mut buffer =
                crate::buffer::Buffer::new(BufferId::next(), path.clone());
            buffer.language_id = "python";
            manager.send(Job::Sync(buffer.clone()));
            let (tx, rx) = crossbeam_channel::bounded(1);
            let uri = Url::from_file_path(&path).unwrap();
            manager.send(Job::Request {
                buffer,
                method: "textDocument/completion".into(),
                params: json!({"textDocument":{"uri":uri},"position":{"line":0,"character":0}}),
                callback: Box::new(move |result| {
                    tx.send(result).unwrap();
                }),
            });
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        };
        // Plain project: the gated server is skipped, no server serves python.
        let plain = tempfile::tempdir().unwrap();
        let error = request(plain.path()).unwrap_err();
        assert!(
            error.message.contains("No enabled language server"),
            "{error:?}"
        );
        // Laravel project (artisan at the root): the gated server answers.
        let app = tempfile::tempdir().unwrap();
        std::fs::write(app.path().join("artisan"), "<?php").unwrap();
        let (_, value) = request(app.path()).unwrap();
        assert_eq!(value[0]["label"], "mock_completion");
    }
    #[test]
    fn control_disable_hands_the_language_over_and_enable_restores_it() {
        use lapce_rpc::buffer::BufferId;
        let mock = || registry::Server {
            languages: vec!["python".into()],
            command: "python3".into(),
            args: vec![
                concat!(env!("CARGO_MANIFEST_DIR"), "/src/lsp/mock_server.py")
                    .into(),
            ],
            ..registry::Server::default()
        };
        let registry = registry::Registry {
            enabled: true,
            auto_install: false,
            phpactor_opt_in: true,
            servers: HashMap::from([
                (
                    "first".into(),
                    registry::Server {
                        priority: 10,
                        ..mock()
                    },
                ),
                ("second".into(), mock()),
            ]),
        };
        let root = tempfile::tempdir().unwrap();
        let manager = Manager::with_registry(
            Some(root.path().to_path_buf()),
            CoreRpcHandler::new(),
            Ok(registry),
        );
        let path = root.path().join("file.py");
        std::fs::write(&path, "orig").unwrap();
        let mut buffer = crate::buffer::Buffer::new(BufferId::next(), path);
        buffer.language_id = "python";
        manager.send(Job::Sync(buffer));
        let control = |action: &str, name: &str| {
            let (tx, rx) = crossbeam_channel::bounded(1);
            manager.send(Job::Control {
                action: action.into(),
                name: name.into(),
                callback: Box::new(move |result| {
                    tx.send(result).unwrap();
                }),
            });
            rx.recv_timeout(Duration::from_secs(15)).unwrap()
        };
        let first = control("status", "first").unwrap();
        assert_eq!(first.state, "running");
        assert!(first.features.iter().any(|f| f == "Code completion"));
        // Disable: first stops, python goes to the next enabled provider.
        let off = control("disable", "first").unwrap();
        assert_eq!(off.state, "disabled");
        assert!(!off.enabled);
        let second = control("status", "second").unwrap();
        assert_eq!(second.state, "running");
        // Enable again: first is the provider and second is stopped.
        let on = control("enable", "first").unwrap();
        assert!(on.enabled);
        assert_eq!(control("status", "first").unwrap().state, "running");
        assert_eq!(control("status", "second").unwrap().state, "stopped");
        // Restart keeps exactly one running client for the provider.
        control("restart", "first").unwrap();
        assert_eq!(control("status", "first").unwrap().state, "running");
        // Bad requests are errors, never silent no-ops.
        assert!(control("enable", "no-such-server").is_err());
        assert!(control("explode", "first").is_err());
    }
    #[test]
    fn provider_features_only_list_what_the_client_wires() {
        let caps = json!({"completionProvider":{}, "renameProvider": true,
            "hoverProvider": false, "definitionProvider": true});
        assert_eq!(
            provider_features("other", &caps),
            vec!["Code completion", "Go to definition"]
        );
        let with_diag = json!({"diagnosticProvider": {}});
        assert_eq!(provider_features("phpantom", &with_diag), vec!["Diagnostics"]);
    }
    #[test]
    fn phpactor_is_not_spawned_without_a_workspace() {
        use lapce_rpc::buffer::BufferId;
        let registry = || registry::Registry {
            enabled: true,
            auto_install: false,
            phpactor_opt_in: true,
            servers: HashMap::from([(
                "php".into(),
                registry::Server {
                    languages: vec!["php".into()],
                    command: "phpactor".into(),
                    args: vec!["language-server".into()],
                    ..registry::Server::default()
                },
            )]),
        };
        let request = |root: Option<&std::path::Path>| {
            let manager = Manager::with_registry(
                root.map(|r| r.to_path_buf()),
                CoreRpcHandler::new(),
                Ok(registry()),
            );
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("file.php");
            std::fs::write(&path, "<?php").unwrap();
            let mut buffer =
                crate::buffer::Buffer::new(BufferId::next(), path.clone());
            buffer.language_id = "php";
            manager.send(Job::Sync(buffer.clone()));
            let (tx, rx) = crossbeam_channel::bounded(1);
            let uri = Url::from_file_path(&path).unwrap();
            manager.send(Job::Request {
                buffer,
                method: "textDocument/hover".into(),
                params: json!({"textDocument":{"uri":uri},"position":{"line":0,"character":0}}),
                callback: Box::new(move |result| {
                    tx.send(result).unwrap();
                }),
            });
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        };
        // No workspace: refused by the guard before any spawn attempt - no
        // cwd or parent-directory fallback can be reached.
        let error = request(None).unwrap_err();
        assert!(
            error.message.contains("requires an open folder"),
            "{error:?}"
        );
        // The predicate stays narrow: only the stock phpactor entry is
        // workspace-dependent; single-file-capable servers are untouched.
        assert!(workspace_dependent(&registry().servers["php"]));
        assert!(!workspace_dependent(&registry::Server {
            command: "rust-analyzer".into(),
            ..registry::Server::default()
        }));
        assert!(!workspace_dependent(&registry::Server {
            command: "/opt/my-php-ls".into(),
            ..registry::Server::default()
        }));
    }
    #[test]
    fn mock_stdio_roundtrip_sync_completion_hover_definition() {
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new("python3");
        command.arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/lsp/mock_server.py"
        ));
        let client = Client::start(
            command,
            Some(root.path()),
            json!({}),
            CoreRpcHandler::new(),
            "mock",
        )
        .unwrap();
        let path = root.path().join("file.py");
        let uri = Url::from_file_path(&path).unwrap();
        client.sync(&path, "python", "λ🙂", 1).unwrap();
        let params =
            json!({"textDocument":{"uri":uri},"position":{"line":0,"character":0}});
        let completion = client
            .request("textDocument/completion", params.clone())
            .unwrap();
        assert_eq!(completion[0]["label"], "mock_completion");
        let hover = client
            .request("textDocument/hover", params.clone())
            .unwrap();
        assert_eq!(hover["contents"]["value"], "λ🙂");
        client.sync(&path, "python", "changed", 2).unwrap();
        assert_eq!(
            client
                .request("textDocument/hover", params.clone())
                .unwrap()["contents"]["value"],
            "changed"
        );
        assert_eq!(
            client.request("textDocument/definition", params).unwrap()["uri"],
            uri.as_str()
        );
        assert_eq!(
            client
                .request("completionItem/resolve", completion[0].clone())
                .unwrap()["detail"],
            "resolved"
        );
        client.save(&path).unwrap();
        client.close(&path);
        client.shutdown();
        assert!(!client.alive());
    }
    #[test]
    fn mixed_typescript_workspace_opens_documents_only_on_their_provider() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = registry::Registry::default();
        registry.auto_install = false;
        for name in ["typescript", "tsz"] {
            let server = registry.servers.get_mut(name).unwrap();
            server.enabled = true;
            server.command = "python3".into();
            server.args = vec![
                concat!(env!("CARGO_MANIFEST_DIR"), "/src/lsp/mock_server.py")
                    .into(),
            ];
            server.packages.clear();
        }
        let manager = Manager::with_registry(
            Some(root.path().into()),
            CoreRpcHandler::new(),
            Ok(registry),
        );
        let open = |filename: &str| {
            let path = root.path().join(filename);
            std::fs::write(&path, "export const value = 1;\n").unwrap();
            let uri = Url::from_file_path(&path).unwrap();
            let buffer = crate::buffer::Buffer::new(
                lapce_rpc::buffer::BufferId::next(),
                path,
            );
            let (tx, rx) = crossbeam_channel::bounded(1);
            manager.send(Job::Request {
                buffer,
                method: "test/openDocuments".into(),
                params: json!({}),
                callback: Box::new(move |result| {
                    tx.send(result).unwrap();
                }),
            });
            let (_, opened) =
                rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            (uri, opened)
        };
        // Start TSZ, then start the stock server for JS while the TS buffer
        // remains open. Neither server gets the other's didOpen notification.
        let (ts, known_to_tsz) = open("example.ts");
        let (js, known_to_stock) = open("example.js");
        assert_eq!(known_to_tsz, json!([ts]));
        assert_eq!(known_to_stock, json!([js]));
        assert_eq!(open("example.ts").1, json!([ts]));
        manager.send(Job::Shutdown);
    }

    #[test]
    #[ignore = "requires a separately installed official tsz-lsp binary"]
    fn real_tsz_diagnostics_through_editor_proxy() {
        let root = tempfile::tempdir().unwrap();
        let mut registry = registry::Registry::default();
        registry.auto_install = false;
        let tsz = registry.servers.get_mut("tsz").unwrap();
        tsz.enabled = true;
        let binary = PathBuf::from(std::env::var_os("LAPCE_TEST_TSZ_LSP").unwrap());
        assert!(binary.is_absolute() && binary.is_file());
        tsz.command = binary.into_os_string().into_string().unwrap();

        let core = CoreRpcHandler::new();
        let manager = Manager::with_registry(
            Some(root.path().into()),
            core.clone(),
            Ok(registry),
        );
        for (filename, text) in [
            ("scratch.ts", "export const bad: number = 'wrong';\n"),
            ("scratch.tsx", "export const alsoBad: number = 'wrong';\n"),
        ] {
            let path = root.path().join(filename);
            std::fs::write(&path, text).unwrap();
            let uri = Url::from_file_path(&path).unwrap();
            manager.send(Job::Sync(crate::buffer::Buffer::new(
                lapce_rpc::buffer::BufferId::next(),
                path,
            )));
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut saw_error = false;
            while Instant::now() < deadline {
                if let Ok(lapce_rpc::core::CoreRpc::Notification(notification)) =
                    core.rx().recv_timeout(Duration::from_millis(100))
                    && let CoreNotification::PublishDiagnostics {
                        diagnostics,
                        source,
                    } = *notification
                    && source.as_deref() == Some("tsz")
                    && diagnostics.uri == uri
                    && diagnostics.diagnostics.iter().any(|item| {
                        item.code == Some(lsp_types::NumberOrString::Number(2322))
                    })
                {
                    saw_error = true;
                    break;
                }
            }
            assert!(
                saw_error,
                "TSZ did not report the expected error in {filename}"
            );
        }
        manager.send(Job::Shutdown);
    }

    #[test]
    #[ignore = "explicit real language server integration smoke"]
    fn real_pyright_features() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("smoke.py");
        let text = "def greet(name: str) -> str:\n    return name\nvalue = greet('world')\nwrong: int = 'bad'\nvalue.\n";
        std::fs::write(&path, text).unwrap();
        let mut command =
            Command::new(std::env::var("LAPCE_TEST_LSP_COMMAND").unwrap());
        command.arg("--stdio");
        let core = CoreRpcHandler::new();
        let client = Client::start(
            command,
            Some(root.path()),
            json!({}),
            core.clone(),
            "pyright",
        )
        .unwrap();
        client.sync(&path, "python", text, 1).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let uri = Url::from_file_path(&path).unwrap();
        let definition = client.request("textDocument/definition", json!({"textDocument":{"uri":uri},"position":{"line":2,"character":10}})).unwrap();
        assert!(!definition.is_null(), "{definition}");
        let hover = client.request("textDocument/hover", json!({"textDocument":{"uri":uri},"position":{"line":2,"character":10}})).unwrap();
        assert!(!hover.is_null(), "{hover}");
        let completion = client.request("textDocument/completion", json!({"textDocument":{"uri":uri},"position":{"line":4,"character":6}})).unwrap();
        assert!(
            completion["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
                || completion.as_array().is_some_and(|items| !items.is_empty()),
            "{completion}"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut found = false;
        while Instant::now() < deadline {
            if let Ok(lapce_rpc::core::CoreRpc::Notification(notification)) =
                core.rx().recv_timeout(Duration::from_millis(100))
            {
                if let CoreNotification::PublishDiagnostics { diagnostics, .. } =
                    *notification
                    && diagnostics.uri == uri
                    && !diagnostics.diagnostics.is_empty()
                {
                    found = true;
                    break;
                }
            }
        }
        assert!(found, "real server diagnostics were not received");
        client.shutdown();
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use lapce_rpc::proxy::{
        ProxyHandler, ProxyNotification, ProxyRequest, ProxyResponse,
        ProxyRpcHandler,
    };
    #[test]
    fn dispatcher_roundtrip_and_diagnostics() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file.py");
        std::fs::write(&path, "original").unwrap();
        let core = CoreRpcHandler::new();
        let proxy = ProxyRpcHandler::new();
        let mut dispatcher =
            crate::dispatch::Dispatcher::new(core.clone(), proxy.clone());
        let registry = registry::Registry {
            enabled: true,
            auto_install: false,
            phpactor_opt_in: true,
            servers: HashMap::from([(
                "mock".into(),
                registry::Server {
                    languages: vec!["python".into()],
                    command: "python3".into(),
                    args: vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/src/lsp/mock_server.py"
                        )
                        .into(),
                    ],
                    ..registry::Server::default()
                },
            )]),
        };
        dispatcher.test_lsp(root.path().to_path_buf(), registry);
        dispatcher.handle_notification(ProxyNotification::Completion {
            request_id: 42,
            path: path.clone(),
            input: "orig".into(),
            position: Position::new(0, 0),
        });
        let mut completion = false;
        let mut diagnostics = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(completion && diagnostics) && Instant::now() < deadline {
            if let Ok(lapce_rpc::core::CoreRpc::Notification(n)) =
                core.rx().recv_timeout(Duration::from_millis(100))
            {
                match *n {
                    CoreNotification::CompletionResponse {
                        request_id,
                        resp,
                        ..
                    } => {
                        assert_eq!(request_id, 42);
                        assert!(matches!(
                            resp,
                            lsp_types::CompletionResponse::Array(_)
                        ));
                        completion = true;
                    }
                    CoreNotification::PublishDiagnostics { diagnostics: d, .. } => {
                        assert_eq!(d.diagnostics[0].message, "mock diagnostic");
                        diagnostics = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(completion && diagnostics);
        for request in [
            ProxyRequest::GetHover {
                request_id: 1,
                path: path.clone(),
                position: Position::new(0, 0),
            },
            ProxyRequest::GetDefinition {
                request_id: 2,
                path: path.clone(),
                position: Position::new(0, 0),
            },
        ] {
            let (tx, rx) = crossbeam_channel::bounded(1);
            proxy.request_async(request, move |result| {
                tx.send(result).unwrap();
            });
            if let lapce_rpc::proxy::ProxyRpc::Request(id, request) =
                proxy.rx().recv().unwrap()
            {
                dispatcher.handle_request(id, request);
            }
            let response = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
            assert!(matches!(
                response,
                ProxyResponse::HoverResponse { .. }
                    | ProxyResponse::GetDefinitionResponse { .. }
            ));
        }
        dispatcher.handle_notification(ProxyNotification::Shutdown {});
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    #[test]
    fn php_stdio_crash_recovery_reopens_retained_documents() {
        use lapce_rpc::buffer::BufferId;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Recovery.php");
        std::fs::write(&path, "<?php class Recovery {}").unwrap();
        let registry = registry::Registry {
            enabled: true,
            auto_install: false,
            phpactor_opt_in: false,
            servers: HashMap::from([(
                "mock-php".into(),
                registry::Server {
                    languages: vec!["php".into()],
                    command: "python3".into(),
                    args: vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/src/lsp/mock_server.py"
                        )
                        .into(),
                    ],
                    ..Default::default()
                },
            )]),
        };
        let manager = Manager::with_registry(
            Some(temp.path().into()),
            CoreRpcHandler::new(),
            Ok(registry),
        );
        let buffer = crate::buffer::Buffer::new(BufferId::next(), path.clone());
        let uri = Url::from_file_path(&path).unwrap();
        let request = |method: &str| {
            let (tx, rx) = crossbeam_channel::bounded(1);
            manager.send(Job::Request {buffer:buffer.clone(),method:method.into(),params:json!({"textDocument":{"uri":uri},"position":{"line":0,"character":0}}),callback:Box::new(move |result|{let _=tx.send(result);})});
            rx.recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|err| {
                    Err(error(format!(
                        "mock PHP callback not delivered within 5s: {err}"
                    )))
                })
        };
        let (first_id, first) = request("textDocument/completion").unwrap();
        assert_eq!(first[0]["label"], "mock_completion");
        assert!(request("test/crash").is_err());
        let deadline = Instant::now() + Duration::from_secs(5);
        let (next_id, hover) = loop {
            match request("textDocument/hover") {
                Ok(result) => break result,
                Err(err) => {
                    assert!(
                        Instant::now() < deadline,
                        "mock PHP did not recover within 5s: {err:?}"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        assert_ne!(first_id, next_id);
        assert_eq!(hover["contents"]["value"], "<?php class Recovery {}");
    }
    #[test]
    fn failed_server_start_returns_error_and_reaps_child() {
        let mut command = Command::new("python3");
        command.args(["-c", "import sys;sys.exit(1)"]);
        let result =
            Client::start(command, None, json!({}), CoreRpcHandler::new(), "exit");
        assert!(result.is_err());
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.sender.send(Job::Shutdown);
    }
}
