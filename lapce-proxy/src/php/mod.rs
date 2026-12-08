//! Sole workspace-index owner, shared between local tabs in this process.
//! Cross-process ownership is enforced by Tantivy's writer lock: lock errors
//! are reported, never hidden by recreating or opening a second index.
use crossbeam_channel::{Sender, unbounded};
use lapce_index::php::{cache::Engine, scanner::FileSymbols};
use std::hash::{Hash, Hasher};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
#[derive(Default)]
pub struct Snapshot {
    pub files: BTreeMap<PathBuf, FileSymbols>,
    pub state: String,
    pub generation: u64,
}
struct Owner {
    core: Mutex<Vec<lapce_rpc::core::WeakCoreRpcHandler>>,
    root: PathBuf,
    composer: Mutex<lapce_index::php::composer::Composer>,
    tx: Sender<Vec<PathBuf>>,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    snapshot: Arc<Mutex<Snapshot>>,
}
/// Attribute added to hover results whose type came from a container binding:
/// `php:via-binding:<declared>><concrete>`.
pub const VIA_BINDING: &str = "php:via-binding:";
/// Attribute added to hover results whose property type was inferred from a
/// typed constructor parameter assigned to `$this->x` (not a declared property).
pub const VIA_CONSTRUCTOR: &str = "php:via-constructor";
/// Result of [`Manager::property_owner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyOwner {
    /// The declared class (completion).
    pub declared: String,
    /// The concrete class from a single container binding, else `declared`
    /// (go-to, hover).
    pub resolved: String,
    /// True when the property type was inferred from constructor injection
    /// (`$this->x = $x`), so the property itself is not declared in the class.
    pub injected: bool,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        let _ = self.tx.send(vec![]);
    }
}
#[derive(Clone)]
pub struct Manager(Arc<Owner>);
#[derive(Clone)]
pub struct Changes(Weak<Owner>);
impl Changes {
    pub fn changed(&self, paths: Vec<PathBuf>) {
        if let Some(owner) = self.0.upgrade() {
            let mut composer = owner.composer.lock().unwrap();
            let paths = paths
                .into_iter()
                .filter_map(|p| lapce_index::php::events::normalize(&p))
                .filter(|p| {
                    lapce_index::php::events::relevant(&owner.root, &composer, p)
                })
                .collect::<Vec<_>>();
            if paths.is_empty() {
                return;
            }
            if paths.iter().any(|p| {
                p.file_name().is_some_and(|n| {
                    n == "composer.json"
                        || n == "composer.lock"
                        || n == "installed.json"
                })
            }) {
                *composer = lapce_index::php::composer::Composer::load(&owner.root);
                owner.core.lock().unwrap().retain(|core| {
                    core.notify(lapce_rpc::core::CoreNotification::PhpFramework {
                        laravel: composer.laravel,
                    })
                });
            }
            owner.epoch.fetch_add(1, Ordering::Release);
            let _ = owner.tx.send(paths);
        }
    }
}
static OWNERS: OnceLock<Mutex<HashMap<PathBuf, Weak<Owner>>>> = OnceLock::new();
pub fn index_dir(cache: &Path, root: &Path) -> PathBuf {
    // Preserve the existing app-owned index path during ownership transfer.
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hash);
    cache
        .join("indexes")
        .join(format!("{:016x}", hash.finish()))
}
impl Manager {
    pub fn start(root: PathBuf, cache: PathBuf) -> Self {
        Self::start_with_core(root, cache, None)
    }
    pub fn start_with_core(
        root: PathBuf,
        cache: PathBuf,
        core: Option<lapce_rpc::core::CoreRpcHandler>,
    ) -> Self {
        let original_root = root.clone();
        let root = root.canonicalize().unwrap_or(root);
        let mut owners = OWNERS.get_or_init(Default::default).lock().unwrap();
        if let Some(owner) = owners.get(&root).and_then(Weak::upgrade) {
            if let Some(core) = core {
                let laravel = owner.composer.lock().unwrap().laravel;
                core.notification(lapce_rpc::core::CoreNotification::PhpFramework {
                    laravel,
                });
                let weak = core.downgrade();
                let mut observers = owner.core.lock().unwrap();
                if !observers.iter().any(|entry| entry.same(&weak)) {
                    observers.push(weak);
                }
            }
            return Self(owner);
        }
        let (tx, rx) = unbounded::<Vec<PathBuf>>();
        let cancel = Arc::new(AtomicBool::new(false));
        let epoch = Arc::new(AtomicU64::new(0));
        let snapshot = Arc::new(Mutex::new(Snapshot {
            state: "opening".into(),
            ..Default::default()
        }));
        let composer = lapce_index::php::composer::Composer::load(&root);
        if let Some(core) = &core {
            core.notification(lapce_rpc::core::CoreNotification::PhpFramework {
                laravel: composer.laravel,
            });
        }
        let owner = Arc::new(Owner {
            core: Mutex::new(core.iter().map(|core| core.downgrade()).collect()),
            composer: Mutex::new(composer),
            root: root.clone(),
            tx,
            cancel: cancel.clone(),
            epoch: epoch.clone(),
            snapshot: snapshot.clone(),
        });
        owners.insert(root.clone(), Arc::downgrade(&owner));
        let error_snapshot = snapshot.clone();
        let spawn = std::thread::Builder::new()
            .name("PHP project index".into())
            .spawn(move || {
                let dir = index_dir(&cache, &original_root);
                let mut attempts = 0;
                let mut engine = loop {
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    match Engine::open(&dir) {
                        Ok(engine) => break engine,
                        Err(e) => {
                            attempts += 1;
                            if attempts >= 30 {
                                snapshot.lock().unwrap().state =format!("failed: {e}; waiting for relevant change to retry");
                                if rx.recv().is_err(){return;}attempts=0;
                            }
                            snapshot.lock().unwrap().state =
                                format!("waiting for index: {e}");
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                };
                {
                    let mut s = snapshot.lock().unwrap();
                    s.files = engine.snapshot();
                    s.state = "indexing".into();
                }
                let mut dirty = BTreeSet::new();
                loop {
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let started = epoch.load(Ordering::Acquire);
                    snapshot.lock().unwrap().state = "indexing".into();
                    match engine.reconcile(&root, &dirty, &cancel) {
                        Ok(progress) if !progress.cancelled => {
                            let mut s = snapshot.lock().unwrap();
                            s.files = engine.snapshot();
                            s.generation += 1;
                            s.state = format!(
                                "ready: {} parsed, {} reused, {} removed{}",
                                progress.parsed,
                                progress.reused,
                                progress.removed,
                                if progress.warnings.is_empty() {
                                    String::new()
                                } else {
                                    format!(", {} warnings", progress.warnings.len())
                                }
                            );
                        }
                        Ok(_) => return,
                        Err(e) => {
                            snapshot.lock().unwrap().state = format!("failed: {e}")
                        }
                    }
                    dirty.clear();
                    // Events received during a pass are retained and reconciled, not
                    // dropped. Debounce the burst, not a fixed polling loop.
                    if epoch.load(Ordering::Acquire) == started {
                        match rx.recv() {
                            Ok(paths) => dirty.extend(paths),
                            Err(_) => return,
                        }
                    }
                    while let Ok(paths) = rx.recv_timeout(Duration::from_millis(120))
                    {
                        dirty.extend(paths);
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                    }
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                }
            });
        if let Err(error) = spawn {
            error_snapshot.lock().unwrap().state =
                format!("failed to start worker: {error}");
        }
        Self(owner)
    }
    pub fn changes(&self) -> Changes {
        Changes(Arc::downgrade(&self.0))
    }
    pub fn completion_query(
        &self,
        token: &str,
        kinds: &[String],
        container: Option<&str>,
        static_only: Option<bool>,
        allow_nonpublic: bool,
        limit: usize,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        self.completion_query_scoped(None, &[], token, kinds, container, static_only, allow_nonpublic, limit)
    }
    /// Class of `$this-><property>` for `class`: the property is looked up on
    /// the class and its ancestors (nearest first, depth 32), skipping static
    /// and, on ancestors, private declarations. `declared` is the recorded
    /// class of the typed property or promoted constructor parameter (use it
    /// for completion); `resolved` is the concrete class when that type has
    /// exactly one container binding, else the same as `declared` (use it for
    /// go-to and hover). Typed properties declared in traits are not recorded,
    /// so they give None. None also for unknown, untyped or conflicting
    /// declarations. One pass over the snapshot, no per-ancestor rescans.
    pub fn property_owner(&self, class: &str, property: &str) -> Option<PropertyOwner> {
        use lapce_index::php::scanner::Kind;
        use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
        let property = property.trim_start_matches('$');
        let state = self.0.snapshot.lock().unwrap();
        let mut props = Vec::new();
        let mut parents: HashMap<String, Vec<&String>> = HashMap::new();
        let mut bindings = Vec::new();
        for s in state.files.values().flat_map(|f| f.symbols.iter()) {
            match s.kind {
                Kind::Property if s.name.trim_start_matches('$') == property && !s.is_static => props.push(s),
                Kind::Class | Kind::Trait => {
                    parents
                        .entry(s.qualified.to_lowercase())
                        .or_default()
                        .extend(s.related.iter());
                }
                Kind::Binding => bindings.push(s),
                _ => {}
            }
        }
        let mut frontier = VecDeque::from([(class.to_owned(), 0usize)]);
        let mut seen = HashSet::new();
        let mut declared: Option<&String> = None;
        let mut injected = false;
        while let Some((owner, depth)) = frontier.pop_front() {
            if depth > 32 || !seen.insert(owner.to_lowercase()) {
                continue;
            }
            let types: BTreeSet<&String> = props
                .iter()
                .filter(|s| {
                    s.container.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&owner))
                        && (depth == 0 || s.visibility.as_deref() != Some("private"))
                })
                .filter_map(|s| s.related.first())
                .collect();
            match types.len() {
                0 => {}
                1 => {
                    declared = types.into_iter().next();
                    // Provenance: every declaring symbol at this level that
                    // carries the type came from constructor injection.
                    injected = props
                        .iter()
                        .filter(|s| {
                            s.container.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&owner))
                                && (depth == 0 || s.visibility.as_deref() != Some("private"))
                                && s.related.first().is_some()
                        })
                        .all(|s| {
                            s.attributes
                                .iter()
                                .any(|a| a == lapce_index::php::property_types::CONSTRUCTOR_INJECTED_ATTRIBUTE)
                        });
                    break;
                }
                _ => return None,
            }
            if let Some(next) = parents.get(&owner.to_lowercase()) {
                frontier.extend(next.iter().map(|r| ((*r).clone(), depth + 1)));
            }
        }
        let declared = declared?.clone();
        // Contextual bindings (->when()->needs()) are not indexed, so a single
        // binding can be the wrong answer for one consumer.
        let suffix = format!("::binding:{}", declared.to_lowercase());
        let targets: BTreeSet<&String> = bindings
            .iter()
            .filter(|s| s.qualified.to_lowercase().ends_with(&suffix))
            .filter_map(|s| s.target.as_ref())
            .collect();
        let resolved = if targets.len() == 1 {
            targets.into_iter().next().cloned().unwrap_or_else(|| declared.clone())
        } else {
            declared.clone()
        };
        Some(PropertyOwner { declared, resolved, injected })
    }
    /// Declared single-class return type of the global function `name`, looked
    /// up as `namespace\name` first, then `name` (PHP's fallback). Case-
    /// insensitive. None when the function is unknown, untyped, or its
    /// candidates disagree.
    pub fn function_return(&self, name: &str, namespace: &str) -> Option<String> {
        use lapce_index::php::{return_types::RETURN_ATTRIBUTE, scanner::Kind};
        let name = name.trim_start_matches('\\');
        let state = self.0.snapshot.lock().unwrap();
        let wanted = |q: &str| -> Option<Option<String>> {
            let mut seen = std::collections::BTreeSet::new();
            let mut any = false;
            for s in state.files.values().flat_map(|f| f.symbols.iter()) {
                if s.kind == Kind::Function && s.qualified.eq_ignore_ascii_case(q) {
                    any = true;
                    if let Some(c) = s.attributes.iter().find_map(|a| a.strip_prefix(RETURN_ATTRIBUTE)) {
                        seen.insert(c.to_owned());
                    } else {
                        seen.insert(String::new());
                    }
                }
            }
            any.then(|| (seen.len() == 1).then(|| seen.into_iter().next()).flatten().filter(|c| !c.is_empty()))
        };
        if !name.contains('\\') && !namespace.is_empty() {
            let q = format!("{}\\{name}", namespace.trim_matches('\\'));
            // A function found in the namespace decides, typed or not.
            if let Some(found) = wanted(&q) {
                return found;
            }
        }
        wanted(name).flatten()
    }
    /// `name(...)->` completion: members of the function's declared return
    /// class, or the normal state and no members when it is unresolved.
    #[allow(clippy::too_many_arguments)]
    pub fn completion_query_function(
        &self,
        function: &str,
        namespace: &str,
        token: &str,
        kinds: &[String],
        static_only: Option<bool>,
        limit: usize,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        match self.function_return(function, namespace) {
            Some(class) => {
                self.completion_query_scoped(None, &[], token, kinds, Some(&class), static_only, false, limit)
            }
            None => (self.0.snapshot.lock().unwrap().state.clone(), vec![]),
        }
    }
    /// `$this->property->` completion: members of the property's declared
    /// type. An unresolvable property gives the normal index state and an
    /// empty list, never the enclosing class's members.
    #[allow(clippy::too_many_arguments)]
    pub fn completion_query_receiver(
        &self,
        class: &str,
        property: &str,
        concrete: bool,
        preferred_namespace: Option<&str>,
        preferred_imports: &[String],
        token: &str,
        kinds: &[String],
        static_only: Option<bool>,
        allow_nonpublic: bool,
        limit: usize,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        match self.property_owner(class, property) {
            Some(owner) => {
                let (state, mut symbols) = self.completion_query_scoped(
                    preferred_namespace,
                    preferred_imports,
                    token,
                    kinds,
                    Some(if concrete { &owner.resolved } else { &owner.declared }),
                    static_only,
                    allow_nonpublic,
                    limit,
                );
                // Contextual bindings (->when()->needs()) are not indexed, so
                // a single-binding answer can be wrong for one consumer. Mark
                // the source so hover can say where the type came from.
                if concrete && owner.resolved != owner.declared {
                    let mark = format!("{VIA_BINDING}{}>{}", owner.declared, owner.resolved);
                    for s in &mut symbols {
                        s.attributes.push(mark.clone());
                    }
                }
                // Constructor-injected properties are inferred, not declared:
                // say so, so hover does not present the type as written.
                if owner.injected {
                    for s in &mut symbols {
                        s.attributes.push(VIA_CONSTRUCTOR.to_string());
                    }
                }
                (state, symbols)
            }
            None => (self.0.snapshot.lock().unwrap().state.clone(), vec![]),
        }
    }
    pub fn completion_query_scoped(
        &self,
        preferred_namespace: Option<&str>,
        preferred_imports: &[String],
        token: &str,
        kinds: &[String],
        container: Option<&str>,
        static_only: Option<bool>,
        allow_nonpublic: bool,
        limit: usize,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        let mut owners = std::collections::BTreeSet::new();
        if let Some(container) = container {
            owners.insert(container.to_owned());
            let state = self.0.snapshot.lock().unwrap();
            let mut frontier = vec![container.to_owned()];
            let mut depth = 0;
            while let Some(owner) = frontier.pop() {
                depth += 1;
                if depth > 128 {
                    break;
                }
                for symbol in state
                    .files
                    .values()
                    .flat_map(|f| &f.symbols)
                    .filter(|s| s.qualified == owner)
                {
                    for related in &symbol.related {
                        if owners.insert(related.clone()) {
                            frontier.push(related.clone());
                        }
                    }
                }
            }
        }
        self.query_filtered_scoped(token, limit, preferred_namespace, preferred_imports, |s| {
            let kind = format!("{:?}", s.kind).to_lowercase();
            (kinds.is_empty() || kinds.contains(&kind))
                && match (container, s.container.as_deref()) {
                    (Some(_), Some(owner)) => owners.contains(owner),
                    (None, None) => true,
                    _ => false,
                }
                && static_only.is_none_or(|required| {
                    s.is_static == required
                        || required && kind == "constant"
                        || s.attributes.iter().any(|a| a == "laravel:local-scope")
                })
                && (s.visibility.as_deref().is_none_or(|v| v == "public")
                    || allow_nonpublic
                        && (s.container.as_deref() == container
                            || s.visibility.as_deref() != Some("private")))
        })
    }
    fn query_filtered(
        &self,
        prefix: &str,
        limit: usize,
        accept: impl Fn(&lapce_index::php::scanner::Symbol) -> bool,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        self.query_filtered_scoped(prefix, limit, None, &[], accept)
    }
    fn query_filtered_scoped(
        &self,
        prefix: &str,
        limit: usize,
        preferred_namespace: Option<&str>,
        preferred_imports: &[String],
        accept: impl Fn(&lapce_index::php::scanner::Symbol) -> bool,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        let state = self.0.snapshot.lock().unwrap();
        let prefix = prefix.to_lowercase();
        let preferred_imports_set = preferred_imports.iter().map(|name| name.to_lowercase()).collect::<std::collections::HashSet<_>>();
        let mut matches = state
            .files
            .iter()
            .flat_map(|(path, file)| {
                file.symbols
                    .iter()
                    .filter(|s| {
                        // Container bindings and listener edges are index data for navigation and
                        // DI, never a completion or symbol-search result.
                        !s.kind.index_only()
                            && accept(s)
                            && (subsequence(&s.name, &prefix)
                                || subsequence(&s.qualified, &prefix))
                    })
                    .map(move |s| (path, s))
            })
            .collect::<Vec<_>>();
        // Only the bounded prefix is needed; sorting all 50k candidates made
        // every broad query pay O(N log N). Cache lowercase once per match,
        // select top K in O(N), then sort those K for stable display order.
        let mut ranked = matches
            .drain(..)
            .map(|(path, s)| {
                let lower = s.name.to_lowercase();
                (
                    (
                        !lower.starts_with(&prefix),
                        if !preferred_imports_set.is_empty() && preferred_imports_set.contains(&s.qualified.to_lowercase()) { 0u8 }
                        else if preferred_namespace.is_some_and(|namespace| s.namespace.eq_ignore_ascii_case(namespace)) { 1 }
                        else if preferred_namespace.is_some() || !preferred_imports.is_empty() { 2 }
                        else { 0 },
                        (preferred_namespace.is_some() || !preferred_imports.is_empty())
                            && path.strip_prefix(&self.0.root).unwrap_or(path).components().next().is_some_and(|part| part.as_os_str() == "vendor"),
                        s.name.len(),
                        lower,
                        path,
                        s.byte,
                        &s.qualified,
                        format!("{:?}", s.kind),
                        s.is_static,
                    ),
                    (path, s),
                )
            })
            .collect::<Vec<_>>();
        let cap = limit.min(1000);
        if cap < ranked.len() {
            ranked.select_nth_unstable_by(cap, |a, b| a.0.cmp(&b.0));
            ranked.truncate(cap);
        }
        ranked.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let symbols = ranked
            .into_iter()
            .map(|(_, symbol)| symbol)
            .take(limit.min(1000))
            .map(|(path, s)| lapce_rpc::proxy::PhpIndexSymbol {
                path: path.clone(),
                name: s.name.clone(),
                qualified: s.qualified.clone(),
                kind: format!("{:?}", s.kind).to_lowercase(),
                namespace: s.namespace.clone(),
                container: s.container.clone(),
                visibility: s.visibility.clone(),
                is_static: s.is_static,
                alias: s.alias.clone(),
                target: s.target.clone(),
                attributes: s.attributes.clone(),
                byte: s.byte,
                end: s.end,
                line: s.line,
                column: s.column,
            })
            .collect();
        (state.state.clone(), symbols)
    }
    pub fn query(
        &self,
        prefix: &str,
        limit: usize,
    ) -> (String, Vec<lapce_rpc::proxy::PhpIndexSymbol>) {
        self.query_filtered(prefix, limit, |_| true)
    }
}
// Candidate prefilter only. Final matching/ranking remains Nucleo in the app.
fn subsequence(text: &str, pattern: &str) -> bool {
    if text.is_ascii() && pattern.is_ascii() {
        let mut chars = text.bytes();
        return pattern
            .bytes()
            .all(|c| chars.by_ref().any(|t| t.eq_ignore_ascii_case(&c)));
    }
    let mut chars = text.chars().flat_map(char::to_lowercase);
    pattern
        .chars()
        .flat_map(char::to_lowercase)
        .all(|c| chars.by_ref().any(|t| t == c))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn wait_ready(manager: &Manager) {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if manager.query("", 1).0.starts_with("ready:") {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("worker state: {}", manager.query("", 1).0);
    }
    #[test]
    fn top_k_same_byte_alias_has_deterministic_winner() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("project")).unwrap();
        let manager =
            Manager::start(temp.path().join("project"), temp.path().join("cache"));
        wait_ready(&manager);
        let mut symbols = lapce_index::php::scanner::scan(
            "<?php class Model {public function same(){}}",
            &AtomicBool::new(false),
        )
        .unwrap();
        let mut alias = symbols
            .symbols
            .iter()
            .find(|s| s.name == "same")
            .unwrap()
            .clone();
        alias.is_static = true;
        alias.target = Some(alias.qualified.clone());
        symbols.symbols.push(alias);
        {
            let mut snapshot = manager.0.snapshot.lock().unwrap();
            snapshot.files.insert("fixture.php".into(), symbols);
            snapshot.state = "ready: fixture".into();
        }
        let one = manager.query("same", 1).1;
        let two = manager.query("same", 1).1;
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].qualified, two[0].qualified);
        assert_eq!(one[0].is_static, two[0].is_static);
        assert!(!one[0].is_static);
    }
    #[test]
    fn ascii_and_unicode_prefilter_keep_subsequence_semantics() {
        for (text, token, want) in [
            ("UserModel", "um", true),
            ("UserModel", "uz", false),
            ("ÉcoleModèle", "ém", true),
            ("User", "", true),
        ] {
            assert_eq!(subsequence(text, token), want);
        }
    }
    #[test]
    #[ignore]
    fn native_2000_file_index_latency_and_rss() {
        fn rss_kib() -> u64 {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("VmRSS:"))
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|v| v.parse().ok())
                })
                .unwrap_or(0)
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("composer.json"),
            r#"{"autoload":{"psr-4":{"Bench\\":"src/"}}}"#,
        )
        .unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        for i in 0..2000 {
            std::fs::write(root.join(format!("src/Model{i}.php")),format!("<?php namespace Bench; class Model{i} {{public function save(){{}} public function name(){{}} public function find(){{}} public function all(){{}}}} ")).unwrap();
        }
        let before = rss_kib();
        let start = std::time::Instant::now();
        let manager = Manager::start(root.clone(), temp.path().join("cache"));
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut cold_queries = Vec::new();
        while !manager.query("Model", 1).0.starts_with("ready:") {
            assert!(std::time::Instant::now() < deadline, "indexing deadline");
            let now = std::time::Instant::now();
            manager.query("Model", 1000);
            cold_queries.push(now.elapsed().as_secs_f64() * 1000.);
            std::thread::sleep(Duration::from_millis(5));
        }
        let cold_ms = start.elapsed().as_secs_f64() * 1000.;
        let after = rss_kib();
        assert_eq!(
            manager
                .0
                .snapshot
                .lock()
                .unwrap()
                .files
                .values()
                .flat_map(|f| &f.symbols)
                .filter(|s| s.kind == lapce_index::php::scanner::Kind::Class)
                .count(),
            2000
        );
        let generation = manager.0.snapshot.lock().unwrap().generation;
        let changed = root.join("src/Model500.php");
        std::fs::write(&changed,"<?php namespace Bench; class ChangedModel500 {public function save(){}} ").unwrap();
        let start = std::time::Instant::now();
        manager.changes().changed(vec![changed]);
        let mut queries = Vec::new();
        let mut reconcile_ms = None;
        while manager.0.snapshot.lock().unwrap().generation == generation
            || queries.len() < 200
        {
            assert!(start.elapsed() < Duration::from_secs(120));
            let now = std::time::Instant::now();
            let (_, symbols) = manager.completion_query(
                "Model",
                &["class".into()],
                None,
                None,
                false,
                1000,
            );
            assert!(!symbols.is_empty());
            queries.push(now.elapsed().as_secs_f64() * 1000.);
            if reconcile_ms.is_none()
                && manager.0.snapshot.lock().unwrap().generation != generation
            {
                reconcile_ms = Some(start.elapsed().as_secs_f64() * 1000.);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let incremental_ms =
            reconcile_ms.unwrap_or_else(|| start.elapsed().as_secs_f64() * 1000.);
        let manifest_path = index_dir(&temp.path().join("cache"), &root).join("indexed-files-v1.json");
        let manifest_bytes = std::fs::metadata(&manifest_path).unwrap().len();
        let manifest: lapce_index::php::cache::IndexedFilesManifest = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        // Composer manifests are also indexed as searchable files. Assert
        // exact PHP fixture coverage, not a false all-file count of 2000.
        assert_eq!(manifest.files.iter().filter(|file| file.path.extension().is_some_and(|ext| ext == "php")).count(), 2000);
        assert_eq!(manifest.files.iter().flat_map(|file| &file.symbols).filter(|symbol| symbol.kind == lapce_index::php::scanner::Kind::Class).count(), 2000);
        let peak_rss = std::fs::read_to_string("/proc/self/status").ok().and_then(|status|status.lines().find(|line|line.starts_with("VmHWM:")).and_then(|line|line.split_whitespace().nth(1)).and_then(|value|value.parse::<u64>().ok())).unwrap_or(0);
        println!("manifest2000 bytes={manifest_bytes} files={} peak_rss_kib={peak_rss}", manifest.files.len());
        assert!(!manager.query("ChangedModel500", 10).1.is_empty());
        queries.sort_by(f64::total_cmp);
        let p95 = queries
            .get(queries.len().saturating_sub(1) * 95 / 100)
            .copied()
            .unwrap_or(0.);
        println!(
            "native2000 files=2000 cold_ms={cold_ms:.3} incremental_ms={incremental_ms:.3} rss_before_kib={before} rss_after_kib={after} cold_query_max_ms={:.3} warm_query_p95_ms={p95:.3} samples={} state={}",
            cold_queries.into_iter().fold(0., f64::max),
            queries.len(),
            manager.query("", 0).0
        );
    }
    #[test]
    fn framework_notifications_refresh_from_composer_and_prune_dead_observers() {
        use lapce_rpc::core::CoreRpc;
        use lapce_rpc::core::{CoreNotification, CoreRpcHandler};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let core = CoreRpcHandler::new();
        let manager = Manager::start_with_core(
            root.clone(),
            t.path().join("cache"),
            Some(core.clone()),
        );
        let received = core.rx().recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            matches!(received,CoreRpc::Notification(n) if matches!(*n,CoreNotification::PhpFramework {laravel:false}))
        );
        std::fs::write(
            root.join("composer.lock"),
            r#"{"packages":[{"name":"laravel/framework"}]}"#,
        )
        .unwrap();
        manager.changes().changed(vec![root.join("composer.lock")]);
        let received = core.rx().recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            matches!(received,CoreRpc::Notification(n) if matches!(*n,CoreNotification::PhpFramework {laravel:true}))
        );
        assert!(lapce_index::php::events::relevant(
            &root,
            &manager.0.composer.lock().unwrap(),
            &root.join("vendor/composer/installed.json")
        ));
        drop(core);
        manager.changes().changed(vec![root.join("composer.lock")]);
        assert!(manager.0.core.lock().unwrap().is_empty());
    }
    #[test]
    #[ignore]
    fn native_50k_proxy_baseline() {
        use lapce_index::php::scanner::{Kind, Symbol};
        let (tx, _rx) = unbounded();
        let snapshot = Snapshot {
            state: "ready: synthetic".into(),
            generation: 1,
            files: BTreeMap::from([(
                "vendor/fixture.php".into(),
                FileSymbols {
                    malformed: false,
                    symbols: (0..50000)
                        .map(|i| Symbol {
                            name: format!("Model{i}"),
                            qualified: format!("Vendor\\Package{i}\\Model{i}"),
                            kind: Kind::Class,
                            namespace: format!("Vendor\\Package{i}"),
                            container: None,
                            visibility: None,
                            is_static: false,
                            alias: None,
                            target: None,
                            attributes: vec![],
                            related: vec![],
                            byte: 0,
                            end: 0,
                            line: 0,
                            column: 0,
                        })
                        .collect(),
                },
            )]),
        };
        let owner = Arc::new(Owner {
            core: Mutex::new(vec![]),
            root: PathBuf::new(),
            composer: Mutex::new(Default::default()),
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(AtomicU64::new(0)),
            snapshot: Arc::new(Mutex::new(snapshot)),
        });
        let manager = Manager(owner);
        for token in ["Model49", ""] {
            let mut samples = vec![];
            for _ in 0..5 {
                let start = std::time::Instant::now();
                let (_, rows) = manager.completion_query(
                    token,
                    &["class".into()],
                    None,
                    None,
                    false,
                    1000,
                );
                assert!(!rows.is_empty());
                samples.push(start.elapsed().as_secs_f64() * 1000.);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "native50k proxy token={token:?} min_ms={:.3} median_ms={:.3} no_lsp=true",
                samples[0], samples[2]
            );
        }
        {
            let mut snapshot = manager.0.snapshot.lock().unwrap();
            let symbols = &mut snapshot
                .files
                .get_mut(&PathBuf::from("vendor/fixture.php"))
                .unwrap()
                .symbols;
            for i in 0..64 {
                let mut s = symbols[i].clone();
                s.qualified = format!("Depth{i}");
                s.name = s.qualified.clone();
                s.related = if i < 63 {
                    vec![format!("Depth{}", i + 1)]
                } else {
                    vec![]
                };
                symbols.push(s);
            }
            let mut member = symbols[0].clone();
            member.kind = Kind::Method;
            member.name = "inherited".into();
            member.qualified = "Depth63::inherited".into();
            member.container = Some("Depth63".into());
            symbols.push(member);
        }
        let mut samples = vec![];
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let (_, rows) = manager.completion_query(
                "",
                &["method".into()],
                Some("Depth0"),
                Some(false),
                true,
                1000,
            );
            assert_eq!(rows.len(), 1);
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "native50k proxy depth64 min_ms={:.3} median_ms={:.3}",
            samples[0], samples[2]
        );
    }
    #[test]
    fn completion_filters_before_limit_and_inherits_without_parent_private() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("p");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("A.php"),"<?php namespace App; trait Shared {public function traitMethod(){}} class Base {protected function inherited(){} private function secret(){}} class Child extends Base {use Shared; private function own(){}} ").unwrap();
        let manager = Manager::start(root, t.path().join("cache"));
        wait_ready(&manager);
        let (_, symbols) = manager.completion_query(
            "",
            &["method".into()],
            Some("App\\Child"),
            Some(false),
            true,
            100,
        );
        for name in ["traitMethod", "inherited", "own"] {
            assert!(
                symbols.iter().any(|s| s.name == name),
                "{name}: {symbols:?}"
            );
        }
        assert!(!symbols.iter().any(|s| s.name == "secret"));
        let (_, symbols) = manager.completion_query(
            "inher",
            &["method".into()],
            Some("App\\Child"),
            Some(false),
            true,
            1,
        );
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "inherited");
    }
    #[test]
    fn documented_members_come_with_owner_and_ancestors_only() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("p");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("A.php"), "<?php namespace App; class Base { public function helper() {} } /** @method string helper()\n * @method string label()\n * @property int $id */ class Child extends Base {} class Other { public function label() {} public $id; }").unwrap();
        let manager = Manager::start(root, t.path().join("cache"));
        wait_ready(&manager);
        let (_, symbols) = manager.completion_query(
            "",
            &["method".into(), "property".into()],
            Some("App\\Child"),
            Some(false),
            false,
            100,
        );
        let owned = |container: &str, name: &str| {
            symbols
                .iter()
                .any(|s| s.container.as_deref() == Some(container) && s.name == name)
        };
        let documented = |name: &str| {
            symbols.iter().any(|s| {
                s.name == name && s.attributes.iter().any(|a| a == "phpdoc:member")
            })
        };
        assert!(
            documented("label") && documented("$id") && documented("helper"),
            "{symbols:?}"
        );
        // The ancestor's real member is returned with it, for the app to win.
        assert!(owned("App\\Base", "helper"), "{symbols:?}");
        // An unrelated class's real members are never returned for Child.
        assert!(
            !owned("App\\Other", "label") && !owned("App\\Other", "$id"),
            "{symbols:?}"
        );
    }
    #[test]
    fn restart_and_ignored_watcher_pipeline() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("p");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("A.php"), "<?php class Alpha {}").unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.php\n").unwrap();
        let one = Manager::start(root.clone(), t.path().join("cache"));
        wait_ready(&one);
        drop(one);
        let two = Manager::start(root.clone(), t.path().join("cache"));
        wait_ready(&two);
        assert_eq!(two.query("Alpha", 10).1.len(), 1);
        let generation = two.0.snapshot.lock().unwrap().generation;
        std::fs::write(root.join("ignored.php"), "<?php class Ignored {}").unwrap();
        two.changes().changed(vec![root.join("ignored.php")]);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(generation, two.0.snapshot.lock().unwrap().generation);
        std::fs::write(root.join("A.php"), "<?php class Bravo {}").unwrap();
        two.changes().changed(vec![root.join("A.php")]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && two.query("Bravo", 10).1.is_empty()
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(two.query("Bravo", 10).1.len(), 1);
        assert!(two.query("Alpha", 10).1.is_empty());
        let dir = root.join("module");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("Gone.php"), "<?php class Gone {}").unwrap();
        two.changes().changed(vec![dir.clone()]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && two.query("Gone", 10).1.is_empty()
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(two.query("Gone", 10).1.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
        two.changes().changed(vec![dir]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && !two.query("Gone", 10).1.is_empty()
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(two.query("Gone", 10).1.is_empty());
    }
    #[test]
    fn stable_directory_and_same_process_owner() {
        let root =
            std::env::temp_dir().join(format!("php-owner-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let cache = root.join("cache");
        assert_eq!(index_dir(&cache, &root), index_dir(&cache, &root));
        let one = Manager::start(root.clone(), cache.clone());
        let two = Manager::start(root, cache);
        assert!(Arc::ptr_eq(&one.0, &two.0));
    }
    #[test]
    fn index_only_symbols_never_reach_completion_or_search() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let manager = Manager::start(root.clone(), temp.path().join("cache"));
        let started = std::time::Instant::now();
        while !manager.0.snapshot.lock().unwrap().state.starts_with("ready:") {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        use lapce_index::php::scanner::{Kind, Symbol};
        let symbol = |name: &str, kind: Kind, container: Option<&str>| Symbol {
            name: name.into(),
            qualified: format!("App\\P::{name}"),
            kind,
            namespace: "App".into(),
            container: container.map(str::to_owned),
            visibility: None,
            is_static: false,
            alias: None,
            target: Some("App\\Stripe".into()),
            attributes: vec!["laravel:binding:bind".into()],
            related: vec![],
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        };
        manager.0.snapshot.lock().unwrap().files = BTreeMap::from([(
            root.join("P.php"),
            FileSymbols {
                malformed: false,
                symbols: vec![
                    symbol("Pay", Kind::Binding, Some("App\\P")),
                    symbol("Pay", Kind::Binding, None),
                    symbol("Pay", Kind::Listener, Some("App\\P")),
                    symbol("Pay", Kind::Listener, None),
                    symbol("payNow", Kind::Method, Some("App\\P")),
                ],
            },
        )]);
        let has_binding = |rows: &[lapce_rpc::proxy::PhpIndexSymbol]| {
            rows.iter().any(|r| r.kind == "binding" || r.kind == "listener")
        };
        // Plain prefix and workspace-symbol style query.
        assert!(!has_binding(&manager.query("Pay", 50).1));
        // Every completion shape: no kind filter, an explicit "binding"
        // filter, member and static contexts, global.
        for kinds in [vec![], vec!["binding".to_string()], vec!["method".to_string()]] {
            for (container, static_only) in [
                (None, None),
                (Some("App\\P"), None),
                (Some("App\\P"), Some(false)),
                (Some("App\\P"), Some(true)),
            ] {
                let (_, rows) = manager.completion_query_scoped(
                    None, &[], "", &kinds, container, static_only, true, 50,
                );
                assert!(!has_binding(&rows), "{kinds:?} {container:?} {rows:?}");
            }
        }
        // The real method on the same provider is still returned.
        let (_, rows) = manager.completion_query_scoped(
            None, &[], "pay", &["method".into()], Some("App\\P"), None, true, 50,
        );
        assert!(rows.iter().any(|r| r.name == "payNow"), "{rows:?}");
    }
    #[test]
    fn receiver_query_resolves_bare_property_name_to_type_members() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let manager = Manager::start(root.clone(), temp.path().join("cache"));
        let started = std::time::Instant::now();
        while !manager.0.snapshot.lock().unwrap().state.starts_with("ready:") {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        use lapce_index::php::scanner::{Kind, Symbol};
        let sym = |q: &str, name: &str, kind: Kind, container: Option<&str>, related: &[&str]| Symbol {
            name: name.into(),
            qualified: q.into(),
            kind,
            namespace: "App".into(),
            container: container.map(str::to_owned),
            visibility: None,
            is_static: false,
            alias: None,
            target: None,
            attributes: vec![],
            related: related.iter().map(|r| r.to_string()).collect(),
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        };
        manager.0.snapshot.lock().unwrap().files = BTreeMap::from([(
            root.join("A.php"),
            FileSymbols {
                malformed: false,
                symbols: vec![
                    sym("App\\C", "C", Kind::Class, None, &[]),
                    sym("App\\C::$mailer", "$mailer", Kind::Property, Some("App\\C"), &["App\\Mailer"]),
                    sym("App\\C::foo", "foo", Kind::Method, Some("App\\C"), &[]),
                    sym("App\\Mailer", "Mailer", Kind::Class, None, &[]),
                    sym("App\\Mailer::send", "send", Kind::Method, Some("App\\Mailer"), &[]),
                ],
            },
        )]);
        // Bare name (no `$`) resolves like the symbol's `$mailer`.
        assert_eq!(
            manager.property_owner("App\\C", "mailer").map(|o| o.declared),
            Some("App\\Mailer".to_string())
        );
        let (state, symbols) = manager.completion_query_receiver(
            "App\\C", "mailer", false, None, &[], "", &["method".into()], None, false, 100,
        );
        assert!(state.starts_with("ready:"), "{state}");
        let names = symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["send"]);
        // No binding: declared == resolved, nothing is marked, concrete or not.
        assert!(symbols.iter().all(|s| s.attributes.is_empty()));
        let (_, concrete) = manager.completion_query_receiver(
            "App\\C", "mailer", true, None, &[], "", &["method".into()], None, false, 100,
        );
        assert_eq!(concrete.len(), 1);
        assert!(concrete[0].attributes.iter().all(|a| !a.starts_with(VIA_BINDING)));
        // Function return types: namespaced first, global fallback, ambiguity gives None.
        let f = |q: &str, ret: Option<&str>| {
            let mut s = sym(q, q.rsplit('\\').next().unwrap(), Kind::Function, None, &[]);
            if let Some(r) = ret {
                s.attributes.push(format!("php:return:{r}"));
            }
            s
        };
        let fs = vec![
            f("helper", Some("App\\Mailer")),
            f("App\\helper", None),
            f("untyped", None),
            f("twice", Some("App\\A")),
            f("Other\\twice", Some("App\\B")),
        ];
        manager.0.snapshot.lock().unwrap().files.insert(root.join("F.php"), FileSymbols { malformed: false, symbols: fs });
        assert_eq!(manager.function_return("helper", ""), Some("App\\Mailer".into()));
        assert_eq!(manager.function_return("\\HELPER", "Z"), Some("App\\Mailer".into()));
        // A namespaced function without a return type decides: no fallback.
        assert_eq!(manager.function_return("helper", "App"), None);
        assert_eq!(manager.function_return("untyped", "App"), None);
        assert_eq!(manager.function_return("missing", "App"), None);
        assert_eq!(manager.function_return("twice", ""), Some("App\\A".into()));
        let (state, symbols) = manager.completion_query_function("helper", "", "", &["method".into()], None, 100);
        assert!(state.starts_with("ready:"), "{state}");
        assert_eq!(symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["send"]);
        let (state, symbols) = manager.completion_query_function("nope", "", "", &["method".into()], None, 100);
        assert!(state.starts_with("ready:") && symbols.is_empty());
        // Collection receiver with no vendor/ indexed: normal ready state, empty list.
        let (state, symbols) = manager.completion_query_scoped(
            None, &[], "", &["method".into()], Some("Illuminate\\Support\\Collection"), None, false, 100,
        );
        assert!(state.starts_with("ready:"), "{state}");
        assert!(symbols.is_empty());
        // Unknown property: normal state, no members, no fallback to C.
        let (state, symbols) = manager.completion_query_receiver(
            "App\\C", "nope", false, None, &[], "", &["method".into()], None, false, 100,
        );
        assert!(state.starts_with("ready:"), "{state}");
        assert!(symbols.is_empty());
    }
    #[test]
    fn property_owner_follows_ancestors_and_single_bindings() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let manager = Manager::start(root.clone(), temp.path().join("cache"));
        let started = std::time::Instant::now();
        while !manager.0.snapshot.lock().unwrap().state.starts_with("ready:") {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        use lapce_index::php::scanner::{Kind, Symbol};
        let sym = |q: &str, kind: Kind, container: Option<&str>, related: &[&str], target: Option<&str>| Symbol {
            name: q.rsplit("::").next().unwrap().rsplit('\\').next().unwrap().into(),
            qualified: q.into(),
            kind,
            namespace: "App".into(),
            container: container.map(str::to_owned),
            visibility: None,
            is_static: false,
            alias: None,
            target: target.map(str::to_owned),
            attributes: vec![],
            related: related.iter().map(|r| r.to_string()).collect(),
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        };
        manager.0.snapshot.lock().unwrap().files = BTreeMap::from([
            (
                root.join("C.php"),
                FileSymbols {
                    malformed: false,
                    symbols: vec![
                        sym("App\\C", Kind::Class, None, &["App\\B"], None),
                        sym("App\\C::$pay", Kind::Property, Some("App\\C"), &["App\\Contracts\\Pay"], None),
                        sym("App\\C::$repo", Kind::Property, Some("App\\C"), &["App\\Repo"], None),
                        sym("App\\C::$loose", Kind::Property, Some("App\\C"), &[], None),
                    ],
                },
            ),
            (
                root.join("B.php"),
                FileSymbols {
                    malformed: false,
                    symbols: vec![
                        sym("App\\B", Kind::Class, None, &[], None),
                        sym("App\\B::$mail", Kind::Property, Some("App\\B"), &["App\\Mailer"], None),
                        {
                            let mut s = sym("App\\B::$secret", Kind::Property, Some("App\\B"), &["App\\Hidden"], None);
                            s.visibility = Some("private".into());
                            s
                        },
                        {
                            let mut s = sym("App\\B::$shared", Kind::Property, Some("App\\B"), &["App\\Shared"], None);
                            s.is_static = true;
                            s
                        },
                    ],
                },
            ),
            (
                root.join("P.php"),
                FileSymbols {
                    malformed: false,
                    symbols: vec![
                        sym("App\\P::binding:App\\Contracts\\Pay", Kind::Binding, Some("App\\P"), &[], Some("App\\Stripe")),
                        sym("App\\P::binding:App\\Repo", Kind::Binding, Some("App\\P"), &[], Some("App\\SqlRepo")),
                        sym("App\\Q::binding:App\\Repo", Kind::Binding, Some("App\\Q"), &[], Some("App\\MemRepo")),
                    ],
                },
            ),
        ]);
        // One binding: the concrete class.
        let owner = |c: &str, p: &str| manager.property_owner(c, p);
        let both = |d: &str, r: &str| Some(PropertyOwner { declared: d.into(), resolved: r.into(), injected: false });
        assert_eq!(owner("App\\C", "$pay"), both("App\\Contracts\\Pay", "App\\Stripe"));
        // Two different bindings: stay on the declared type.
        assert_eq!(owner("App\\C", "$repo"), both("App\\Repo", "App\\Repo"));
        // Inherited from the parent class, no binding.
        assert_eq!(owner("App\\C", "$mail"), both("App\\Mailer", "App\\Mailer"));
        // A private property of an ancestor is not visible to the child; the
        // same property read on the declaring class itself is.
        assert_eq!(owner("App\\C", "$secret"), None);
        assert_eq!(owner("App\\B", "$secret"), both("App\\Hidden", "App\\Hidden"));
        // A constructor-injected property is flagged; a declared one is not.
        manager.0.snapshot.lock().unwrap().files.insert(
            root.join("I.php"),
            FileSymbols {
                malformed: false,
                symbols: vec![
                    sym("App\\I", Kind::Class, None, &[], None),
                    {
                        let mut s = sym("App\\I::$svc", Kind::Property, Some("App\\I"), &["App\\Svc"], None);
                        s.attributes = vec![lapce_index::php::property_types::CONSTRUCTOR_INJECTED_ATTRIBUTE.into()];
                        s
                    },
                    sym("App\\I::$decl", Kind::Property, Some("App\\I"), &["App\\Svc"], None),
                ],
            },
        );
        assert_eq!(
            owner("App\\I", "$svc"),
            Some(PropertyOwner { declared: "App\\Svc".into(), resolved: "App\\Svc".into(), injected: true })
        );
        assert_eq!(owner("App\\I", "$decl"), both("App\\Svc", "App\\Svc"));
        // Static properties are skipped.
        assert_eq!(owner("App\\C", "$shared"), None);
        // Untyped and unknown properties.
        assert_eq!(owner("App\\C", "$loose"), None);
        assert_eq!(owner("App\\C", "$nope"), None);
        assert_eq!(owner("App\\Nope", "$pay"), None);
    }
    #[test]
    fn scoped_query_prefers_workspace_namespace_before_result_cap() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let manager = Manager::start(root.clone(), temp.path().join("cache"));
        // Wait for opening worker so it cannot overwrite the deterministic
        // synthetic snapshot while this query regression runs.
        let started = std::time::Instant::now();
        while !manager.0.snapshot.lock().unwrap().state.starts_with("ready:") {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        use lapce_index::php::scanner::{Kind, Symbol};
        let symbol = |name: &str, namespace: &str| Symbol {
            name: name.into(), qualified: format!("{namespace}\\{name}"),
            kind: Kind::Class, namespace: namespace.into(), container: None,
            visibility: None, is_static: false, alias: None, target: None,
            attributes: vec![], related: vec![], byte: 0, end: 1, line: 0, column: 0,
        };
        manager.0.snapshot.lock().unwrap().files = BTreeMap::from([
            (root.join("vendor/a.php"), FileSymbols { malformed:false, symbols:vec![symbol("A", "Vendor")] }),
            (root.join("app/z.php"), FileSymbols { malformed:false, symbols:vec![symbol("LongWorkspaceClass", "App\\Services")] }),
        ]);
        let (_, rows) = manager.completion_query_scoped(Some("App\\Services"), &[], "", &["class".into()], None, None, false, 1);
        assert_eq!(rows[0].qualified, "App\\Services\\LongWorkspaceClass");
        // Exact/prefix evidence still beats proximity on nonempty input.
        let (_, rows) = manager.completion_query_scoped(Some("App\\Services"), &[], "A", &["class".into()], None, None, false, 1);
        assert_eq!(rows[0].qualified, "Vendor\\A");
        let (_, imported) = manager.completion_query_scoped(Some("App\\Services"), &["Vendor\\A".into()], "", &["class".into()], None, None, false, 1);
        assert_eq!(imported[0].qualified, "Vendor\\A");
        let (_, default) = manager.completion_query("", &["class".into()], None, None, false, 1);
        assert_eq!(default[0].qualified, "Vendor\\A");
    }
}
