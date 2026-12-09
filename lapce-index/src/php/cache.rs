//! Incremental reconciliation over the existing Tantivy writer. No second store.
use super::{
    composer::Composer,
    scanner::{self, FileSymbols, Symbol},
};
use crate::{EntryKind, IndexEntry, ProjectIndex, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
const VERSION: u32 = 13;
const MAX_BYTES: u64 = crate::walker::MAX_FILE_BYTES;
#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedFile {
    size: u64,
    modified: u128,
    hash: String,
    symbols: FileSymbols,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Cache {
    version: u32,
    config: String,
    files: BTreeMap<PathBuf, CachedFile>,
}
/// Portable inspection view of the existing authoritative symbol cache.
/// Paths are workspace-relative; `cache_sha256` ties it to the atomic sidecar.
#[derive(Debug, Serialize, Deserialize)]
pub struct IndexedFilesManifest {
    pub version: u32,
    pub cache_sha256: String,
    pub files: Vec<IndexedFile>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub content_hash: String,
    pub malformed: bool,
    pub symbols: Vec<IndexedSymbol>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct IndexedSymbol {
    pub name: String,
    pub qualified: String,
    pub kind: scanner::Kind,
    pub line: usize,
    pub column: usize,
}

fn manifest_bytes(
    root: &Path,
    cache: &Cache,
    cache_bytes: &[u8],
) -> std::io::Result<Vec<u8>> {
    let manifest = IndexedFilesManifest {
        version: 1,
        cache_sha256: format!("{:x}", Sha256::digest(cache_bytes)),
        files: cache
            .files
            .iter()
            .filter_map(|(path, file)| {
                let relative = path.strip_prefix(root).ok()?;
                let portable = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                Some(IndexedFile {
                    path: PathBuf::from(portable),
                    content_hash: file.hash.clone(),
                    malformed: file.symbols.malformed,
                    symbols: file
                        .symbols
                        .symbols
                        .iter()
                        .map(|symbol| IndexedSymbol {
                            name: symbol.name.clone(),
                            qualified: symbol.qualified.clone(),
                            kind: symbol.kind.clone(),
                            line: symbol.line,
                            column: symbol.column,
                        })
                        .collect(),
                })
            })
            .collect(),
    };
    struct BoundedBytes(Vec<u8>);
    impl Write for BoundedBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0.len().saturating_add(bytes.len()) > 64 * 1024 * 1024 {
                return Err(std::io::Error::other(
                    "indexed-files inspection manifest exceeds 64MiB",
                ));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = BoundedBytes(Vec::new());
    serde_json::to_writer(&mut output, &manifest).map_err(std::io::Error::other)?;
    Ok(output.0)
}
fn atomic_sidecar(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub visited: usize,
    pub parsed: usize,
    pub reused: usize,
    pub removed: usize,
    pub cancelled: bool,
    pub warnings: Vec<String>,
}
/// Sorted lowercase name and qualified-name keys over the hot snapshot, so a
/// prefix query is a binary search plus the matches, not a scan (and a
/// lowercase allocation) of every symbol. Rebuilt whenever the snapshot is.
#[derive(Default)]
struct PrefixIndex {
    /// (lowercase key, file ordinal, symbol ordinal), sorted by key.
    keys: Vec<(String, u32, u32)>,
}
impl PrefixIndex {
    fn build(hot: &BTreeMap<PathBuf, FileSymbols>) -> Self {
        let mut keys = Vec::new();
        for (file, f) in hot.values().enumerate() {
            for (sym, s) in f.symbols.iter().enumerate() {
                if s.kind.index_only() {
                    continue;
                }
                let (file, sym) = (file as u32, sym as u32);
                let name = s.name.to_lowercase();
                if s.qualified.eq_ignore_ascii_case(&name) {
                    keys.push((name, file, sym));
                } else {
                    keys.push((s.qualified.to_lowercase(), file, sym));
                    keys.push((name, file, sym));
                }
            }
        }
        keys.sort_unstable();
        Self { keys }
    }
    /// (file ordinal, symbol ordinal) of every symbol with a key starting
    /// with `prefix` (already lowercase), in file then symbol order, once each.
    fn matches(&self, prefix: &str) -> Vec<(u32, u32)> {
        let start = self.keys.partition_point(|(k, _, _)| k.as_str() < prefix);
        let mut found: Vec<(u32, u32)> = self.keys[start..]
            .iter()
            .take_while(|(k, _, _)| k.starts_with(prefix))
            .map(|(_, f, s)| (*f, *s))
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }
}
pub struct Engine {
    pub index: ProjectIndex,
    cache: Cache,
    cache_path: PathBuf,
    hot: Mutex<(BTreeMap<PathBuf, FileSymbols>, PrefixIndex)>,
    manifest_valid: bool,
    cache_sha256: String,
    manifest_failed_for: Option<String>,
}
fn metadata(path: &Path) -> std::io::Result<(u64, u128)> {
    let m = path.metadata()?;
    Ok((
        m.len(),
        m.modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    ))
}
fn key(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
/// Hard cap for the persisted symbol sidecar. It is also a memory guard: the
/// parsed cache is held three times (engine, hot map, proxy snapshot).
const SIDECAR_CAP: usize = 64 * 1024 * 1024;
fn is_vendor(vendor: &Path, path: &Path) -> bool {
    // An empty vendor path (no Composer vendor dir) would match every path.
    !vendor.as_os_str().is_empty() && path.starts_with(vendor)
}
/// Vendor files only feed completion for project code. Imports and attributes
/// are used while scanning, never by a query, and private members are returned
/// only when completing inside the same class. Project files are never trimmed.
fn trim_vendor(symbols: &mut FileSymbols) {
    symbols.symbols.retain(|s| {
        !matches!(s.kind, scanner::Kind::Import | scanner::Kind::Attribute)
            && !s.kind.index_only()
            && !(matches!(
                s.kind,
                scanner::Kind::Method
                    | scanner::Kind::Property
                    | scanner::Kind::Constant
            ) && s.visibility.as_deref() == Some("private"))
    });
}
/// Serialise the cache within `cap`. Tier 1 trims vendor symbols; tier 2 drops
/// vendor members and keeps vendor types and functions; tier 3 drops all vendor
/// symbols. Each tier adds a warning. Project symbols are never dropped; if they
/// alone exceed `cap` the pass fails as before.
fn fit_sidecar(
    next: &mut Cache,
    vendor: &Path,
    cap: usize,
    warnings: &mut Vec<String>,
) -> std::io::Result<Vec<u8>> {
    for (path, file) in next.files.iter_mut() {
        if is_vendor(vendor, path) {
            trim_vendor(&mut file.symbols);
        }
    }
    let mut bytes = serde_json::to_vec(&*next).map_err(std::io::Error::other)?;
    if bytes.len() > cap {
        for (path, file) in next.files.iter_mut() {
            if is_vendor(vendor, path) {
                file.symbols.symbols.retain(|s| {
                    !matches!(
                        s.kind,
                        scanner::Kind::Method
                            | scanner::Kind::Property
                            | scanner::Kind::Constant
                    )
                });
            }
        }
        warnings.push(format!(
            "Vendor members omitted: the symbol sidecar exceeded {} MiB",
            cap >> 20
        ));
        bytes = serde_json::to_vec(&*next).map_err(std::io::Error::other)?;
    }
    if bytes.len() > cap {
        // Tier 3: vendor types and functions go too, so a huge vendor tree
        // never makes the whole pass fail. Project symbols are untouched; the
        // language server still resolves vendor classes.
        for (path, file) in next.files.iter_mut() {
            if is_vendor(vendor, path) {
                file.symbols.symbols.clear();
            }
        }
        warnings.push(format!(
            "Vendor symbols omitted: the symbol sidecar still exceeded {} MiB",
            cap >> 20
        ));
        bytes = serde_json::to_vec(&*next).map_err(std::io::Error::other)?;
    }
    if bytes.len() > cap {
        return Err(std::io::Error::other(format!(
            "symbol sidecar exceeds {} MiB from project files alone",
            cap >> 20
        )));
    }
    Ok(bytes)
}
pub fn blocked(path: &Path) -> bool {
    path.components().any(|p| {
        matches!(
            p.as_os_str().to_str(),
            Some(".git" | "node_modules" | "target" | ".idea" | ".cache")
        )
    })
}
fn collect(
    root: &Path,
    composer: &Composer,
    cancel: &AtomicBool,
) -> BTreeSet<PathBuf> {
    let paths = Mutex::new(BTreeSet::new());
    let mut roots = vec![(root.to_owned(), false)];
    roots.extend(
        composer
            .roots
            .iter()
            .chain(composer.files.iter())
            .map(|p| (p.clone(), p.starts_with(&composer.vendor))),
    );
    for (base, explicit) in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let base = base.canonicalize().unwrap_or(base);
        let mut builder = ignore::WalkBuilder::new(&base);
        builder.require_git(false).follow_links(false).threads(2);
        if explicit {
            builder
                .git_ignore(false)
                .git_exclude(false)
                .git_global(false);
        }
        builder.filter_entry(|e| !blocked(e.path()));
        builder.build_parallel().run(|| {
            Box::new(|entry| {
                if cancel.load(Ordering::Relaxed) {
                    return ignore::WalkState::Quit;
                }
                if let Ok(entry) = entry {
                    if entry.file_type().is_some_and(|f| f.is_file())
                        && !composer.excluded(entry.path())
                    {
                        if let Ok(path) = entry.path().canonicalize() {
                            if path.starts_with(root) {
                                paths.lock().unwrap().insert(path);
                            }
                        }
                    }
                }
                ignore::WalkState::Continue
            })
        });
    }
    paths.into_inner().unwrap()
}
/// True when `path` is in `dirty` or lies under a path in it (a changed
/// directory dirties its descendants). Looks up each ancestor of `path`
/// instead of comparing against every dirty entry, so a large watcher batch
/// no longer costs files x dirty comparisons. Same result as
/// `dirty.iter().any(|d| path.starts_with(d))`.
fn is_dirty(dirty: &BTreeSet<PathBuf>, path: &Path) -> bool {
    !dirty.is_empty() && path.ancestors().any(|a| dirty.contains(a))
}
fn with_index(
    hot: BTreeMap<PathBuf, FileSymbols>,
) -> (BTreeMap<PathBuf, FileSymbols>, PrefixIndex) {
    let index = PrefixIndex::build(&hot);
    (hot, index)
}
/// Live symbol snapshot for a cache: the per-file symbols plus the derived
/// project-level Laravel roles (never written back to the sidecar).
fn derive_hot(cache: &Cache) -> BTreeMap<PathBuf, FileSymbols> {
    let mut hot: BTreeMap<PathBuf, FileSymbols> = cache
        .files
        .iter()
        .map(|(p, f)| (p.clone(), f.symbols.clone()))
        .collect();
    super::laravel::resolve_inherited_roles(&mut hot);
    hot
}
impl Engine {
    pub fn open(dir: &Path) -> Result<Self> {
        let index = ProjectIndex::open_or_create(dir)?;
        let cache_path = dir.join("php-symbol-cache-v1.json");
        // Bounded cache read. Invalid/version-old cache triggers an atomic rebuild,
        // never deletes the store to work around schema/lock/corruption failures.
        let mut cache_sha256 = String::new();
        let cache = fs::File::open(&cache_path)
            .ok()
            .and_then(|f| {
                let mut bytes = Vec::new();
                f.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() > 64 * 1024 * 1024 {
                    None
                } else {
                    cache_sha256 = format!("{:x}", Sha256::digest(&bytes));
                    serde_json::from_slice::<Cache>(&bytes).ok()
                }
            })
            .filter(|c| {
                c.version == VERSION
                    && !dir.join("php-cache-commit.pending").exists()
            })
            .unwrap_or_default();
        #[derive(Deserialize)]
        struct ManifestHeader {
            version: u32,
            cache_sha256: String,
        }
        let manifest_valid = (|| -> Option<bool> {
            let file = fs::File::open(dir.join("indexed-files-v1.json")).ok()?;
            let mut bytes = Vec::new();
            file.take(64 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() > 64 * 1024 * 1024 {
                return None;
            }
            // Unknown fields are skipped, not allocated as a second symbol map.
            let manifest: ManifestHeader = serde_json::from_slice(&bytes).ok()?;
            Some(manifest.version == 1 && manifest.cache_sha256 == cache_sha256)
        })()
        .unwrap_or(false);
        let hot = Mutex::new(with_index(derive_hot(&cache)));
        Ok(Self {
            index,
            cache,
            cache_path,
            hot,
            manifest_valid,
            cache_sha256,
            manifest_failed_for: None,
        })
    }
    /// Symbols whose name or qualified name starts with `prefix`
    /// (case-insensitive), index-only kinds excluded, file then symbol order,
    /// at most `limit` (capped at 1000).
    pub fn symbols(&self, prefix: &str, limit: usize) -> Vec<(PathBuf, Symbol)> {
        let prefix = prefix.to_lowercase();
        let hot = self.hot.lock().unwrap();
        let (files, index) = &*hot;
        let mut out = Vec::new();
        // Matches come sorted by file ordinal, so one forward walk of the
        // file map serves them all (no per-match lookup, no clone of misses).
        let mut walk = files.iter().enumerate().peekable();
        for (file, sym) in index.matches(&prefix).into_iter().take(limit.min(1000)) {
            while walk.next_if(|(n, _)| (*n as u32) < file).is_some() {}
            let Some((n, (path, f))) = walk.peek() else {
                break;
            };
            if *n as u32 != file {
                continue;
            }
            if let Some(s) = f.symbols.get(sym as usize) {
                out.push(((*path).clone(), s.clone()));
            }
        }
        out
    }
    pub fn snapshot(&self) -> BTreeMap<PathBuf, FileSymbols> {
        self.hot.lock().unwrap().0.clone()
    }
    pub fn reconcile(
        &mut self,
        root: &Path,
        dirty: &BTreeSet<PathBuf>,
        cancel: &AtomicBool,
    ) -> Result<Progress> {
        let canonical = root.canonicalize()?;
        let root = canonical.as_path();
        let dirty = dirty
            .iter()
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
            .collect::<BTreeSet<_>>();
        let composer = Composer::load(root);
        let mut progress = Progress {
            warnings: composer.warnings.clone(),
            ..Default::default()
        };
        let candidates = collect(root, &composer, cancel);
        let force = self.cache.version != VERSION
            || self.cache.config != composer.fingerprint;
        let mut next = Cache {
            version: VERSION,
            config: composer.fingerprint.clone(),
            files: BTreeMap::new(),
        };
        let mut replacements = Vec::new();
        for path in candidates {
            if cancel.load(Ordering::Relaxed) {
                progress.cancelled = true;
                return Ok(progress);
            }
            progress.visited += 1;
            let Ok((size, modified)) = metadata(&path) else {
                continue;
            };
            if size > MAX_BYTES {
                continue;
            }
            let old = self.cache.files.get(&path);
            if !force
                && !is_dirty(&dirty, &path)
                && old.is_some_and(|f| f.size == size && f.modified == modified)
            {
                next.files.insert(path, old.unwrap().clone());
                progress.reused += 1;
                continue;
            }
            let mut bytes = Vec::new();
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
                || bytes.len() as u64 > MAX_BYTES
                || bytes.contains(&0)
            {
                continue;
            }
            let Ok(source) = String::from_utf8(bytes) else {
                continue;
            };
            let hash = format!("{:x}", Sha256::digest(source.as_bytes()));
            if !force && old.is_some_and(|f| f.hash == hash) {
                let mut reused = old.unwrap().clone();
                reused.size = size;
                reused.modified = modified;
                next.files.insert(path, reused);
                progress.reused += 1;
                continue;
            }
            let relative = key(root, &path);
            let language = crate::language_for_path(&path);
            let mut entries = Vec::new();
            let symbols = if language == "php" {
                match scanner::scan_laravel(&source, cancel, composer.laravel) {
                    Ok(symbols) => {
                        // Build once per parsed PHP file. Repeated nth(line)
                        // scans from byte zero for every symbol in large files.
                        let source_lines = source.lines().collect::<Vec<_>>();
                        for symbol in &symbols.symbols {
                            if matches!(
                                symbol.kind,
                                scanner::Kind::Import | scanner::Kind::Attribute
                            ) || symbol.kind.index_only()
                            {
                                continue;
                            }
                            entries.push(IndexEntry {
                                path: relative.clone(),
                                kind: EntryKind::SymbolDef,
                                language: language.clone(),
                                symbol: Some(symbol.qualified.clone()),
                                line: symbol.line as u64,
                                col: symbol.column as u64,
                                body: source_lines
                                    .get(symbol.line)
                                    .copied()
                                    .unwrap_or("")
                                    .to_owned(),
                            });
                        }
                        symbols
                    }
                    Err(e) => {
                        if cancel.load(Ordering::Relaxed) {
                            progress.cancelled = true;
                            return Ok(progress);
                        }
                        progress.warnings.push(e);
                        FileSymbols::default()
                    }
                }
            } else {
                let extracted = match language.as_str() {
                    "javascript" => Some(crate::symbols::javascript_definitions(
                        &relative, &source,
                    )),
                    "typescript" => Some(crate::symbols::typescript_definitions(
                        &relative,
                        &source,
                        path.extension().is_some_and(|s| s == "tsx"),
                    )),
                    _ => None,
                };
                if let Some(result) = extracted {
                    match result {
                        Ok(found) => entries.extend(found),
                        Err(error) => {
                            progress.warnings.push(format!("{relative}: {error}"))
                        }
                    }
                }
                FileSymbols::default()
            };
            entries.push(IndexEntry {
                path: relative,
                kind: EntryKind::File,
                language,
                symbol: None,
                line: 0,
                col: 0,
                body: source,
            });
            next.files.insert(
                path.clone(),
                CachedFile {
                    size,
                    modified,
                    hash,
                    symbols,
                },
            );
            replacements.push((path, entries));
            progress.parsed += 1;
        }
        if cancel.load(Ordering::Relaxed) {
            progress.cancelled = true;
            return Ok(progress);
        }
        let removed_count = self
            .cache
            .files
            .keys()
            .filter(|p| !next.files.contains_key(*p))
            .count();
        let manifest_path = self.cache_path.with_file_name("indexed-files-v1.json");
        let metadata_changed = next.files.iter().any(|(path, file)| {
            self.cache.files.get(path).is_none_or(|old| {
                old.size != file.size
                    || old.modified != file.modified
                    || old.hash != file.hash
            })
        });
        if replacements.is_empty()
            && removed_count == 0
            && self.cache.config == next.config
            && self.cache.version == VERSION
            && !metadata_changed
            && ((self.manifest_valid && manifest_path.is_file())
                || self.manifest_failed_for.as_ref() == Some(&self.cache_sha256))
            && !self
                .cache_path
                .with_file_name("php-cache-commit.pending")
                .exists()
        {
            self.cache = next;
            return Ok(progress);
        }
        // Stage all extraction before touching the writer. Readers see old commit
        // until the single commit completes; cancellation never discards it.
        let vendor = composer
            .vendor
            .canonicalize()
            .unwrap_or_else(|_| composer.vendor.clone());
        let cache_bytes =
            fit_sidecar(&mut next, &vendor, SIDECAR_CAP, &mut progress.warnings)?;
        // Inspection output must never veto the authoritative commit.
        let manifest = manifest_bytes(root, &next, &cache_bytes);
        // Crash between Tantivy commit and cache replacement must invalidate
        // metadata reuse on next open. Keep the marker until both are durable.
        let marker = self.cache_path.with_file_name("php-cache-commit.pending");
        let marker_file = fs::File::create(&marker)?;
        marker_file.sync_all()?;
        let result = (|| {
            if self.cache.version != VERSION {
                self.index.clear()?;
            }
            for path in self
                .cache
                .files
                .keys()
                .filter(|p| !next.files.contains_key(*p))
            {
                self.index.remove_path(&key(root, path))?;
                progress.removed += 1;
            }
            for (path, entries) in replacements {
                self.index.remove_path(&key(root, &path))?;
                for entry in entries {
                    self.index.add_entry(&entry)?;
                }
            }
            self.index.commit()
        })();
        if let Err(error) = result {
            self.index.rollback()?;
            return Err(error);
        }
        *self.hot.lock().unwrap() = with_index(derive_hot(&next));
        self.cache = next;
        // Tantivy already committed. Keep the live snapshot consistent even
        // if cache persistence fails; pending marker forces recovery on reopen.
        atomic_sidecar(&self.cache_path, &cache_bytes)?;
        let manifest_result =
            manifest.and_then(|bytes| atomic_sidecar(&manifest_path, &bytes));
        self.cache_sha256 = format!("{:x}", Sha256::digest(&cache_bytes));
        self.manifest_valid = manifest_result.is_ok();
        self.manifest_failed_for =
            (!self.manifest_valid).then(|| self.cache_sha256.clone());
        if let Err(error) = manifest_result {
            if manifest_path.is_file() {
                if let Err(cleanup) = fs::remove_file(&manifest_path) {
                    progress.warnings.push(format!(
                        "Cannot remove stale inspection manifest: {cleanup}"
                    ));
                }
            }
            progress.warnings.push(format!(
                "Indexed-files inspection manifest unavailable: {error}"
            ));
        }
        fs::remove_file(marker)?;
        Ok(progress)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexed_lines_nth_parity_sanity_check() {
        for source in ["", "one", "one\n", "one\r\ntwo\r\n", "café\n\nthree\rfour"]
        {
            let lines = source.lines().collect::<Vec<_>>();
            for line in 0..lines.len() + 3 {
                assert_eq!(
                    lines.get(line).copied().unwrap_or(""),
                    source.lines().nth(line).unwrap_or("")
                );
            }
        }
    }

    #[test]
    fn symbol_bodies_preserve_line_semantics_after_indexing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        fs::create_dir(&root).unwrap();
        let source = "<?php\r\nnamespace App;\r\n// UTF-8 café\r\nclass Invoice {\r\n    public function paid() {}\r\n}\r\n";
        fs::write(root.join("Invoice.php"), source).unwrap();
        let mut engine = Engine::open(&t.path().join("index")).unwrap();
        engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        let symbols = engine.snapshot();
        let expected = symbols
            .values()
            .flat_map(|file| &file.symbols)
            .filter(|symbol| {
                !matches!(
                    symbol.kind,
                    scanner::Kind::Import | scanner::Kind::Attribute
                ) && !symbol.kind.index_only()
            })
            .map(|symbol| {
                (
                    symbol.qualified.clone(),
                    source.lines().nth(symbol.line).unwrap_or("").to_owned(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        assert!(expected.len() >= 2);
        let searcher = engine.index.reader.searcher();
        let docs = searcher
            .search(
                &tantivy::query::AllQuery,
                &tantivy::collector::TopDocs::with_limit(100).order_by_score(),
            )
            .unwrap();
        let mut checked = 0;
        for (_, address) in docs {
            let document: tantivy::TantivyDocument = searcher.doc(address).unwrap();
            if engine
                .index
                .text_value(&document, engine.index.fields.kind)
                .as_deref()
                != Some(EntryKind::SymbolDef.as_str())
            {
                continue;
            }
            let symbol = engine
                .index
                .text_value(&document, engine.index.fields.symbol)
                .unwrap();
            let body = engine
                .index
                .text_value(&document, engine.index.fields.body)
                .unwrap();
            assert_eq!(body, expected[&symbol]);
            checked += 1;
        }
        assert_eq!(checked, expected.len());
    }

    #[test]
    #[ignore = "hosted line-body extraction measurement, not an indexing SLA"]
    fn php_symbol_line_lookup_baseline() {
        use std::{hint::black_box, time::Instant};
        let source = (0..12000)
            .map(|i| format!("    public function synthetic_{i}() {{}}\n"))
            .collect::<String>();
        let lines = (0..12000).step_by(3).collect::<Vec<_>>();
        let start = Instant::now();
        let mut before = 0usize;
        for _ in 0..3 {
            for &line in &lines {
                before +=
                    black_box(source.lines().nth(black_box(line)).unwrap_or(""))
                        .len();
            }
        }
        let before_us = start.elapsed().as_micros();
        let start = Instant::now();
        let mut after = 0usize;
        for _ in 0..3 {
            let indexed = black_box(source.lines().collect::<Vec<_>>());
            for &line in &lines {
                after +=
                    black_box(indexed.get(black_box(line)).copied().unwrap_or(""))
                        .len();
            }
        }
        let after_us = start.elapsed().as_micros();
        assert_eq!(before, after);
        assert!(source.len() < MAX_BYTES as usize);
        println!(
            "PHP_LINE_BODY bytes={} lines=12000 lookups={} repetitions=3 repeated_nth_us={} indexed_lines_us={} equal_body_bytes=true (lookup stage only; not full indexing)",
            source.len(),
            lines.len(),
            before_us,
            after_us
        );
    }

    #[test]
    fn old_cache_version_reparses_unchanged_source() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        let dir = t.path().join("index");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("Invoice.php"), "<?php class Invoice {}").unwrap();
        let cancel = AtomicBool::new(false);
        let mut engine = Engine::open(&dir).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        engine.cache.version = 2;
        let progress = engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert_eq!(progress.parsed, 1);
        assert_eq!(progress.reused, 0);
        assert_eq!(engine.cache.version, VERSION);
    }
    #[test]
    fn laravel_aliases_follow_edits_cache_and_composer_changes() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        let dir = t.path().join("index");
        fs::create_dir(&root).unwrap();
        let composer = root.join("composer.json");
        let model = root.join("Invoice.php");
        fs::write(&composer, r#"{"require":{"laravel/framework":"^12"}}"#).unwrap();
        fs::write(&model,"<?php class Invoice extends \\Illuminate\\Database\\Eloquent\\Model {public function scopePaid($q){}} ").unwrap();
        let cancel = AtomicBool::new(false);
        let mut engine = Engine::open(&dir).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(
            engine
                .symbols("paid", 20)
                .iter()
                .any(|(_, s)| s.name == "paid"
                    && s.target.as_deref() == Some("Invoice::scopePaid"))
        );
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(
            engine
                .snapshot()
                .values()
                .any(|f| f.symbols.iter().any(|s| s.name == "paid"))
        );
        fs::write(&model,"<?php class Invoice extends \\Illuminate\\Database\\Eloquent\\Model {public function scopeDue($q){}} ").unwrap();
        engine
            .reconcile(&root, &BTreeSet::from([model]), &cancel)
            .unwrap();
        assert!(
            !engine
                .snapshot()
                .values()
                .any(|f| f.symbols.iter().any(|s| s.name == "paid"))
        );
        assert!(
            engine
                .snapshot()
                .values()
                .any(|f| f.symbols.iter().any(|s| s.name == "due"))
        );
        fs::write(&composer, "{}").unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(
            !engine
                .snapshot()
                .values()
                .any(|f| f.symbols.iter().any(|s| s.name == "due"))
        );
    }
    #[test]
    fn changes_deletion_rename_cache_reload_and_cancel() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        let dir = t.path().join("index");
        fs::create_dir(&root).unwrap();
        let a = root.join("A.php");
        fs::write(&a, "<?php namespace App; class Alpha {}").unwrap();
        let mut e = Engine::open(&dir).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            e.reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .parsed,
            1
        );
        assert_eq!(e.symbols("Alpha", 10).len(), 1);
        assert_eq!(
            e.reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .parsed,
            0
        );
        // Equal length explicit change must hash even if metadata is ambiguous.
        fs::write(&a, "<?php namespace App; class Bravo {}").unwrap();
        e.reconcile(&root, &BTreeSet::from([a.clone()]), &cancel)
            .unwrap();
        assert!(e.symbols("Alpha", 10).is_empty());
        assert_eq!(e.symbols("Bravo", 10).len(), 1);
        let b = root.join("B.php");
        fs::rename(&a, &b).unwrap();
        let p = e
            .reconcile(&root, &BTreeSet::from([a, b.clone()]), &cancel)
            .unwrap();
        assert_eq!(p.removed, 1);
        assert_eq!(e.symbols("Bravo", 10)[0].0, b);
        cancel.store(true, Ordering::Relaxed);
        fs::remove_file(&b).unwrap();
        assert!(
            e.reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .cancelled
        );
        assert_eq!(e.symbols("Bravo", 10).len(), 1);
        drop(e);
        let mut e = Engine::open(&dir).unwrap();
        assert_eq!(e.symbols("Bravo", 10).len(), 1);
        cancel.store(false, Ordering::Relaxed);
        e.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(e.symbols("Bravo", 10).is_empty());
    }
    #[test]
    fn composer_edit_and_directory_rename_end_to_end() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("p");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("composer.json"),
            r#"{"autoload":{"psr-4":{"App\\":"src"}}}"#,
        )
        .unwrap();
        let file = root.join("src/A.php");
        std::fs::write(
            &file,
            "<?php namespace App; use Vendor\\Thing; #[Entity] class A {}",
        )
        .unwrap();
        let mut engine = Engine::open(&t.path().join("index")).unwrap();
        let cancel = AtomicBool::new(false);
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        let c = Composer::load(&root);
        assert_eq!(c.resolve("App\\A")[0], file);
        assert!(
            engine
                .index
                .symbol_prefix("App\\Thing", "php", 10)
                .unwrap()
                .is_empty()
        );
        std::fs::rename(root.join("src"), root.join("lib")).unwrap();
        std::fs::write(
            root.join("composer.json"),
            r#"{"autoload":{"psr-4":{"App\\":"lib"}}}"#,
        )
        .unwrap();
        let progress = engine
            .reconcile(
                &root,
                &BTreeSet::from([
                    root.join("composer.json"),
                    root.join("src"),
                    root.join("lib"),
                ]),
                &cancel,
            )
            .unwrap();
        assert_eq!(progress.removed, 1);
        assert_eq!(
            engine
                .symbols("A", 10)
                .iter()
                .find(|(_, s)| s.kind == scanner::Kind::Class)
                .unwrap()
                .0,
            root.join("lib/A.php")
        );
        assert_eq!(
            Composer::load(&root).resolve("App\\A")[0],
            root.join("lib/A.php")
        );
    }
    #[test]
    fn interrupted_commit_marker_invalidates_warm_cache() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("project");
        let dir = t.path().join("index");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("A.php"), "<?php class Before {}").unwrap();
        let cancel = AtomicBool::new(false);
        let mut engine = Engine::open(&dir).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        drop(engine);
        fs::write(dir.join("php-cache-commit.pending"), "").unwrap();
        let mut engine = Engine::open(&dir).unwrap();
        assert!(engine.symbols("Before", 10).is_empty());
        assert_eq!(
            engine
                .reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .parsed,
            1
        );
        assert_eq!(engine.symbols("Before", 10).len(), 1);
        assert!(!dir.join("php-cache-commit.pending").exists());
    }
    #[test]
    fn composer_vendor_ignores_and_old_cache_version() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path().join("p");
        let d = t.path().join("i");
        fs::create_dir_all(r.join("vendor/a/b/src")).unwrap();
        fs::create_dir_all(r.join("node_modules")).unwrap();
        fs::write(r.join(".gitignore"), "vendor/\nignored.php\n").unwrap();
        fs::write(r.join("ignored.php"), "<?php class Ignored{}").unwrap();
        fs::write(r.join("node_modules/A.php"), "<?php class Node{}").unwrap();
        fs::write(
            r.join("vendor/a/b/composer.json"),
            r#"{"autoload":{"psr-4":{"Vendor\\":"src"}}}"#,
        )
        .unwrap();
        fs::write(r.join("vendor/a/b/src/Yes.php"), "<?php class Yes{}").unwrap();
        let mut e = Engine::open(&d).unwrap();
        e.reconcile(&r, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(e.symbols("Yes", 10).len(), 1);
        assert!(e.symbols("Ignored", 10).is_empty());
        assert!(e.symbols("Node", 10).is_empty());
        drop(e);
        fs::write(
            d.join("php-symbol-cache-v1.json"),
            r#"{"version":0,"config":"","files":{}}"#,
        )
        .unwrap();
        let mut e = Engine::open(&d).unwrap();
        assert_eq!(
            e.reconcile(&r, &BTreeSet::new(), &AtomicBool::new(false))
                .unwrap()
                .parsed,
            1
        );
    }
    #[test]
    fn portable_manifest_tracks_reopen_edit_rename_delete_and_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(root.join("app/Services")).unwrap();
        let path = root.join("app/Services/InvoiceService.php");
        fs::write(
            &path,
            "<?php namespace App\\Services; class InvoiceService {}",
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let read = || -> IndexedFilesManifest {
            let bytes = fs::read(dir.join("indexed-files-v1.json")).unwrap();
            let manifest: IndexedFilesManifest =
                serde_json::from_slice(&bytes).unwrap();
            let cache = fs::read(dir.join("php-symbol-cache-v1.json")).unwrap();
            assert_eq!(
                manifest.cache_sha256,
                format!("{:x}", Sha256::digest(cache))
            );
            assert_eq!(manifest.version, 1);
            manifest
        };
        let mut engine = Engine::open(&dir).unwrap();
        assert_eq!(
            engine
                .reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .parsed,
            1
        );
        let manifest = read();
        assert_eq!(
            manifest.files[0].path,
            PathBuf::from("app/Services/InvoiceService.php")
        );
        assert!(
            manifest.files[0]
                .symbols
                .iter()
                .any(|s| s.qualified == "App\\Services\\InvoiceService")
        );
        drop(engine);
        let mut engine = Engine::open(&dir).unwrap();
        assert_eq!(
            engine
                .reconcile(&root, &BTreeSet::new(), &cancel)
                .unwrap()
                .reused,
            1
        );
        fs::write(
            &path,
            "<?php namespace App\\Services; class UpdatedBillingService {}",
        )
        .unwrap();
        engine
            .reconcile(&root, &BTreeSet::from([path.clone()]), &cancel)
            .unwrap();
        assert!(
            read().files[0]
                .symbols
                .iter()
                .any(|s| s.name == "UpdatedBillingService")
        );
        let moved = root.join("app/Services/BillingService.php");
        fs::rename(&path, &moved).unwrap();
        engine
            .reconcile(&root, &BTreeSet::from([path, moved.clone()]), &cancel)
            .unwrap();
        assert_eq!(
            read().files[0].path,
            PathBuf::from("app/Services/BillingService.php")
        );
        fs::remove_file(dir.join("indexed-files-v1.json")).unwrap();
        let regenerated =
            engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert_eq!(regenerated.reused, 1);
        assert_eq!(regenerated.parsed, 0);
        assert_eq!(read().files.len(), 1);
        fs::remove_file(moved).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(read().files.is_empty());
        fs::remove_file(dir.join("indexed-files-v1.json")).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert!(read().files.is_empty());
    }

    #[test]
    fn manifest_cancel_leaves_previous_generation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("Before.php");
        fs::write(&path, "<?php class Before {}").unwrap();
        let mut engine = Engine::open(&dir).unwrap();
        engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        let before = fs::read(dir.join("indexed-files-v1.json")).unwrap();
        fs::write(&path, "<?php class After {}").unwrap();
        assert!(
            engine
                .reconcile(&root, &BTreeSet::from([path]), &AtomicBool::new(true))
                .unwrap()
                .cancelled
        );
        assert_eq!(fs::read(dir.join("indexed-files-v1.json")).unwrap(), before);
        assert!(!engine.symbols("Before", 10).is_empty());
    }
    #[test]
    fn metadata_only_change_updates_persistent_fingerprint_without_reparse() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("A.php");
        fs::write(&path, "<?php class A {}").unwrap();
        let cancel = AtomicBool::new(false);
        let mut engine = Engine::open(&dir).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        // Simulate a stale mtime recorded by the old metadata-only early return.
        engine.cache.files.get_mut(&path).unwrap().modified = 0;
        let progress = engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        assert_eq!(progress.parsed, 0);
        assert_eq!(progress.reused, 1);
        let stored: Cache = serde_json::from_slice(
            &fs::read(dir.join("php-symbol-cache-v1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored.files[&path].modified, metadata(&path).unwrap().1);
        assert_ne!(stored.files[&path].modified, 0);
    }

    #[test]
    fn inspection_write_failure_warns_but_commits_live_and_persistent_symbols() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("A.php"), "<?php class Available {}").unwrap();
        let mut engine = Engine::open(&dir).unwrap();
        fs::create_dir(dir.join("indexed-files-v1.json")).unwrap();
        let progress = engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        assert!(
            progress
                .warnings
                .iter()
                .any(|w| w.contains("inspection manifest unavailable"))
        );
        assert_eq!(engine.symbols("Available", 10).len(), 1);
        assert!(!dir.join("php-cache-commit.pending").exists());
        // A repeated no-op must not try the failed inspection write again.
        let repeated = engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(repeated.reused, 1);
        assert!(repeated.warnings.is_empty());
        drop(engine);
        let mut engine = Engine::open(&dir).unwrap();
        assert_eq!(engine.symbols("Available", 10).len(), 1);
        fs::remove_dir(dir.join("indexed-files-v1.json")).unwrap();
        let progress = engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        assert_eq!(progress.reused, 1);
        assert!(dir.join("indexed-files-v1.json").is_file());
    }
    fn sym(name: &str, qualified: &str, kind: scanner::Kind) -> scanner::Symbol {
        scanner::Symbol {
            name: name.into(),
            qualified: qualified.into(),
            kind,
            namespace: String::new(),
            container: None,
            visibility: None,
            is_static: false,
            alias: None,
            target: None,
            attributes: vec![],
            related: vec![],
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        }
    }
    fn hot_of(
        files: Vec<(&str, Vec<scanner::Symbol>)>,
    ) -> BTreeMap<PathBuf, FileSymbols> {
        files
            .into_iter()
            .map(|(p, symbols)| {
                (PathBuf::from(p), FileSymbols { symbols, malformed: false })
            })
            .collect()
    }
    #[test]
    fn prefix_index_matches_name_and_qualified_case_insensitively_once() {
        use scanner::Kind::*;
        let hot = hot_of(vec![
            ("a.php", vec![sym("Invoice", "App\\Invoice", Class), sym("Item", "Item", Class)]),
            ("b.php", vec![sym("paid", "App\\Invoice::paid", Method)]),
        ]);
        let ix = PrefixIndex::build(&hot);
        // By name.
        assert_eq!(ix.matches("inv"), vec![(0, 0)]);
        // By qualified prefix; name == qualified (Item) is indexed once.
        assert_eq!(ix.matches("app\\inv"), vec![(0, 0), (1, 0)]);
        assert_eq!(ix.matches("item"), vec![(0, 1)]);
        // A symbol matching by both name and qualified shows up once.
        let both = hot_of(vec![("c.php", vec![sym("ab", "ab\\x", Class)])]);
        assert_eq!(PrefixIndex::build(&both).matches("a"), vec![(0, 0)]);
        // Empty prefix matches everything, no match gives nothing.
        assert_eq!(ix.matches("").len(), 3);
        assert!(ix.matches("zzz").is_empty());
        assert!(PrefixIndex::build(&BTreeMap::new()).matches("a").is_empty());
    }
    #[test]
    fn prefix_index_excludes_index_only_kinds_by_name_and_qualified() {
        use scanner::Kind::*;
        let hot = hot_of(vec![(
            "p.php",
            vec![
                sym("Pay", "App\\Pay", Binding),
                sym("Paid", "App\\Listeners\\Paid", Listener),
                sym("Payment", "App\\Payment", Class),
            ],
        )]);
        let ix = PrefixIndex::build(&hot);
        assert_eq!(ix.matches("pay"), vec![(0, 2)]);
        assert_eq!(ix.matches("app\\"), vec![(0, 2)]);
    }
    #[test]
    fn engine_symbols_orders_by_file_then_symbol_and_honours_limit() {
        use scanner::Kind::*;
        let hot = hot_of(vec![
            ("a.php", vec![sym("Zed", "Zed", Class), sym("Alpha", "Alpha", Class)]),
            ("b.php", vec![sym("Alps", "Alps", Class)]),
            ("c.php", vec![sym("Alpine", "Alpine", Class)]),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut e = Engine::open(&dir.path().join("index")).unwrap();
        *e.hot.lock().unwrap() = with_index(hot);
        let names: Vec<String> =
            e.symbols("AL", 10).into_iter().map(|(_, s)| s.name).collect();
        assert_eq!(names, ["Alpha", "Alps", "Alpine"]);
        let limited = e.symbols("al", 2);
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[1].0, PathBuf::from("b.php"));
        assert!(e.symbols("none", 5).is_empty());
    }
    #[test]
    fn is_dirty_matches_starts_with_semantics() {
        let dirty: BTreeSet<PathBuf> = ["/p/src/A.php", "/p/lib", "/p/x.y"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let slow = |p: &Path| dirty.iter().any(|d| p.starts_with(d));
        for p in [
            "/p/src/A.php",
            "/p/src/B.php",
            "/p/src",
            "/p/lib",
            "/p/lib/sub/C.php",
            "/p/library/C.php",
            "/p/x.y",
            "/p/x.yz",
            "/p/x.y/z.php",
            "/other",
            "/",
        ] {
            assert_eq!(is_dirty(&dirty, Path::new(p)), slow(Path::new(p)), "{p}");
        }
        assert!(!is_dirty(&BTreeSet::new(), Path::new("/p/a.php")));
    }
    #[test]
    fn authoritative_write_failure_retains_marker_and_consistent_live_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("A.php"), "<?php class Available {}").unwrap();
        let mut engine = Engine::open(&dir).unwrap();
        fs::create_dir(dir.join("php-symbol-cache-v1.json")).unwrap();
        assert!(
            engine
                .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
                .is_err()
        );
        assert_eq!(engine.symbols("Available", 10).len(), 1);
        assert!(dir.join("php-cache-commit.pending").is_file());
        fs::remove_dir(dir.join("php-symbol-cache-v1.json")).unwrap();
        assert_eq!(
            engine
                .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
                .unwrap()
                .reused,
            1
        );
        assert!(!dir.join("php-cache-commit.pending").exists());
        drop(engine);
        assert_eq!(
            Engine::open(&dir).unwrap().symbols("Available", 10).len(),
            1
        );
    }
    fn vendor_fixture(temp: &Path) -> PathBuf {
        let root = temp.join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("vendor/acme/pkg/lib")).unwrap();
        fs::write(
            root.join("composer.json"),
            r#"{"autoload":{"psr-4":{"App\\":"src"}}}"#,
        )
        .unwrap();
        fs::write(
            root.join("vendor/acme/pkg/composer.json"),
            r#"{"name":"acme/pkg","autoload":{"psr-4":{"Acme\\":"lib"}}}"#,
        )
        .unwrap();
        let body = |ns: &str, class: &str| {
            let methods = (0..50)
                .map(|i| format!("public function open{i}() {{}}"))
                .collect::<String>();
            format!(
                "<?php namespace {ns}; use Foo\\Bar; class {class} {{ {methods} private function hidden() {{}} private int $secret = 1; }}"
            )
        };
        fs::write(
            root.join("vendor/acme/pkg/lib/Thing.php"),
            body("Acme", "Thing"),
        )
        .unwrap();
        fs::write(root.join("src/Own.php"), body("App", "Own")).unwrap();
        root
    }
    fn symbols_of(engine: &Engine, file: &str) -> Vec<scanner::Symbol> {
        engine
            .snapshot()
            .into_iter()
            .find(|(path, _)| path.ends_with(file))
            .map(|(_, file)| file.symbols)
            .unwrap_or_default()
    }
    #[test]
    fn vendor_symbols_are_trimmed_and_project_symbols_are_not() {
        let temp = tempfile::tempdir().unwrap();
        let root = vendor_fixture(temp.path());
        let mut engine = Engine::open(&temp.path().join("index")).unwrap();
        engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        let vendor = symbols_of(&engine, "Thing.php");
        let own = symbols_of(&engine, "Own.php");
        assert!(
            vendor.iter().any(|s| s.name == "open0"),
            "vendor public API is kept"
        );
        assert!(!vendor.iter().any(|s| s.kind == scanner::Kind::Import));
        assert!(
            !vendor
                .iter()
                .any(|s| s.name == "hidden" || s.name == "secret")
        );
        assert!(own.iter().any(|s| s.kind == scanner::Kind::Import));
        assert!(
            own.iter().any(|s| s.name == "hidden"),
            "project private members stay"
        );
    }
    #[test]
    fn oversized_sidecar_drops_vendor_members_before_failing() {
        let temp = tempfile::tempdir().unwrap();
        let root = vendor_fixture(temp.path());
        let mut engine = Engine::open(&temp.path().join("index")).unwrap();
        engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        let vendor = root.join("vendor").canonicalize().unwrap();
        let mut warnings = Vec::new();
        let full = fit_sidecar(
            &mut engine.cache.clone(),
            &vendor,
            usize::MAX,
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.is_empty());
        // Tier 2 saves far more than 10 bytes (50 vendor methods).
        let mut cache = engine.cache.clone();
        let fitted =
            fit_sidecar(&mut cache, &vendor, full.len() - 10, &mut warnings)
                .unwrap();
        assert!(fitted.len() < full.len() - 10);
        assert_eq!(warnings.len(), 1);
        let vendor_file = cache
            .files
            .iter()
            .find(|(p, _)| p.ends_with("Thing.php"))
            .unwrap()
            .1;
        assert!(
            vendor_file
                .symbols
                .symbols
                .iter()
                .any(|s| s.name == "Thing"),
            "vendor types stay"
        );
        assert!(
            !vendor_file
                .symbols
                .symbols
                .iter()
                .any(|s| s.name == "open0")
        );
        let own_file = cache
            .files
            .iter()
            .find(|(p, _)| p.ends_with("Own.php"))
            .unwrap()
            .1;
        assert!(
            own_file.symbols.symbols.iter().any(|s| s.name == "open0"),
            "project symbols are never dropped"
        );
        // Project files alone over the cap still fail, with no previous-generation claim.
        let error =
            fit_sidecar(&mut engine.cache.clone(), &vendor, 1, &mut Vec::new())
                .unwrap_err();
        assert!(error.to_string().contains("project files alone"));
    }
    #[test]
    fn oversized_sidecar_drops_all_vendor_symbols_before_failing_project() {
        let temp = tempfile::tempdir().unwrap();
        let root = vendor_fixture(temp.path());
        let mut engine = Engine::open(&temp.path().join("index")).unwrap();
        engine
            .reconcile(&root, &BTreeSet::new(), &AtomicBool::new(false))
            .unwrap();
        let vendor = root.join("vendor").canonicalize().unwrap();
        // Size with every vendor symbol gone = the smallest sidecar tier 3 can
        // produce. A cap one byte above it is reachable only through tier 3.
        let mut bare = engine.cache.clone();
        for (path, file) in bare.files.iter_mut() {
            if is_vendor(&vendor, path) {
                file.symbols.symbols.clear();
            }
        }
        let floor = serde_json::to_vec(&bare).unwrap().len();
        let mut cache = engine.cache.clone();
        let mut warnings = Vec::new();
        let bytes = fit_sidecar(&mut cache, &vendor, floor + 1, &mut warnings)
            .expect("tier 3 makes it fit");
        assert!(bytes.len() <= floor + 1);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[1].contains("Vendor symbols omitted"));
        for (path, file) in &cache.files {
            if is_vendor(&vendor, path) {
                assert!(file.symbols.symbols.is_empty(), "{path:?}");
            }
        }
        let own = cache
            .files
            .iter()
            .find(|(p, _)| p.ends_with("Own.php"))
            .unwrap()
            .1;
        assert!(own.symbols.symbols.iter().any(|s| s.name == "open0"));
        // One byte below the floor: project alone does not fit, still an error.
        assert!(
            fit_sidecar(&mut engine.cache.clone(), &vendor, floor - 1, &mut Vec::new())
                .is_err()
        );
    }
    #[test]
    fn omitted_defaults_round_trip_and_old_caches_still_load() {
        let old = r#"{"name":"A","qualified":"A","kind":"Class","namespace":"","container":null,"visibility":null,"is_static":false,"alias":null,"target":null,"attributes":[],"related":[],"byte":0,"end":1,"line":0,"column":0}"#;
        let symbol: scanner::Symbol = serde_json::from_str(old).unwrap();
        let slim = serde_json::to_string(&symbol).unwrap();
        assert!(
            !slim.contains("container")
                && !slim.contains("is_static")
                && !slim.contains("attributes")
        );
        assert_eq!(
            serde_json::from_str::<scanner::Symbol>(&slim).unwrap(),
            symbol
        );
    }
    #[test]
    fn corrupt_or_wrong_digest_manifest_regenerates_without_reparsing_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let dir = temp.path().join("index");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("A.php"), "<?php class Available {}").unwrap();
        let cancel = AtomicBool::new(false);
        let mut engine = Engine::open(&dir).unwrap();
        engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
        drop(engine);
        for broken in [
            "not json",
            r#"{"version":1,"cache_sha256":"wrong","files":[]}"#,
        ] {
            fs::write(dir.join("indexed-files-v1.json"), broken).unwrap();
            let mut engine = Engine::open(&dir).unwrap();
            let progress =
                engine.reconcile(&root, &BTreeSet::new(), &cancel).unwrap();
            assert_eq!((progress.parsed, progress.reused), (0, 1));
            let repaired: IndexedFilesManifest = serde_json::from_slice(
                &fs::read(dir.join("indexed-files-v1.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(repaired.files.len(), 1);
            assert_ne!(repaired.cache_sha256, "wrong");
        }
    }
}
